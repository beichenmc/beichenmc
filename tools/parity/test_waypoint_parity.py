#!/usr/bin/env python3
"""Compare vanilla locator-bar waypoint packets with beichen's, scenario by scenario.

Each case is one scripted run of headless players on two dimensions. The oracle is `VanillaWaypointOracle.java`, which
drives vanilla's own `ServerWaypointManager`, `WaypointTransmitter` connections (`EntityAzimuthConnection`,
`EntityChunkConnection`, `EntityBlockConnection`) and the `LivingEntity` / `ServerPlayer` attribute hooks, and prints the
wire bytes of every `ClientboundTrackedWaypointPacket` each receiver gets. The probe is `parity-probe waypoint`, which
runs the same hooks the server runs (`gameplay::waypoints::{tracking_start, tracking_end, moved, transmit_changed,
receive_changed, locator_changed, modify_icon}`) on the same ops.

The generator covers: player positions in every distance band (near, in the view, out of the view, past the 332-block
"really far" threshold, past the 6e7 transmit/receive range), view distances and chunk offsets, movement (walk, teleport
across chunks and the view edge), dimension change, leave and rejoin, respawn, spectator and invisible flags, crouch and
helmet (pumpkin) hide modifiers on the transmit range, the receive range, the passenger rule, the waypoint icon
(style and colour), and the `locator_bar` gamerule on and off.

    tools/parity/test_waypoint_parity.py --count 300 --seed 7

Players and transmitters are identified by eid; their uuid is `new UUID(0, eid)` on both sides. The output is compared
line by line per case; within a tick the packets of one receiver are grouped by transmitter and kept in send order.
Exit status is 1 when any case differs.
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

OPS = ['make', 'join', 'leave', 'move', 'transmit', 'receive', 'crouch', 'hide', 'spectator', 'invisible', 'passenger',
       'icon', 'dimension', 'respawn', 'gamerule', 'tick']
DEFAULT_RANGE = 6.0E7
VIEW_DISTANCES = [2, 3, 4, 6, 10, 12]
STYLES = ['minecraft:default', 'minecraft:bowtie']
COLORS = [None, None, 0xFF5555, 0x55FF55, 0x5555FF, 0xFFFF55, -13619152]


def band_distance(rng):
    """A distance from the source to the receiver: every gate of WaypointTransmitter sits in one of these bands."""
    band = rng.random()
    if band < 0.20:
        return rng.uniform(0.0, 20.0)
    if band < 0.40:
        return rng.uniform(20.0, 120.0)
    if band < 0.55:
        return rng.uniform(120.0, 331.0)
    if band < 0.62:
        return rng.uniform(331.5, 333.5)
    if band < 0.85:
        return rng.uniform(333.5, 1500.0)
    if band < 0.93:
        return rng.uniform(1500.0, 40000.0)
    return rng.uniform(DEFAULT_RANGE - 500.0, DEFAULT_RANGE + 500.0)


def place(rng, anchor):
    d = band_distance(rng)
    a = rng.uniform(0.0, 2.0 * math.pi)
    x = anchor[0] + d * math.cos(a)
    z = anchor[1] + d * math.sin(a)
    return [round(x, 3), round(rng.uniform(60.0, 70.0), 3), round(z, 3)]


def chunk_of(pos):
    return math.floor(pos[0]) >> 4, math.floor(pos[2]) >> 4


def case(rng):
    n = rng.randint(2, 5)
    anchor = [rng.uniform(-400.0, 400.0), rng.uniform(-400.0, 400.0)]
    ops = []
    players = {}
    for eid in range(1, n + 1):
        pos = place(rng, anchor)
        cx, cz = chunk_of(pos)
        cx += rng.randint(-4, 4)
        cz += rng.randint(-4, 4)
        make = {'op': 'make', 'eid': eid, 'x': pos[0], 'y': pos[1], 'z': pos[2], 'cx': cx, 'cz': cz,
                'vd': rng.choice(VIEW_DISTANCES), 'style': rng.choice(STYLES)}
        color = rng.choice(COLORS)
        if color is not None:
            make['color'] = color
        if rng.random() < 0.12:
            make['transmit'] = rng.choice([0.0, 100.0, 500.0])
        if rng.random() < 0.12:
            make['receive'] = rng.choice([0.0, 100.0])
        if rng.random() < 0.10:
            make['spectator'] = True
        ops.append(make)
        players[eid] = {'pos': pos, 'joined': False, 'dim': 0, 'crouch': False, 'hide': False, 'spectator': make.get('spectator', False),
                        'locator': True}
    locator = True
    passengers = set()
    for eid in rng.sample(list(players), len(players)):
        if rng.random() < 0.9:
            dim = 0 if rng.random() < 0.85 else 1
            ops.append({'op': 'join', 'eid': eid, 'dim': dim})
            players[eid]['joined'] = True
            players[eid]['dim'] = dim
    ops.append({'op': 'tick'})
    for _ in range(rng.randint(20, 60)):
        eid = rng.choice(list(players))
        p = players[eid]
        roll = rng.random()
        if roll < 0.22:
            ops.append({'op': 'tick'})
        elif roll < 0.42 and p['joined']:
            if rng.random() < 0.3:
                pos = place(rng, anchor)
            else:
                pos = [round(p['pos'][0] + rng.uniform(-6.0, 6.0), 3), p['pos'][1],
                       round(p['pos'][2] + rng.uniform(-6.0, 6.0), 3)]
            p['pos'] = pos
            ops.append({'op': 'move', 'eid': eid, 'x': pos[0], 'y': pos[1], 'z': pos[2]})
        elif roll < 0.48:
            ops.append({'op': 'transmit', 'eid': eid, 'value': rng.choice([DEFAULT_RANGE, 0.0, 250.0])})
        elif roll < 0.53:
            ops.append({'op': 'receive', 'eid': eid, 'value': rng.choice([DEFAULT_RANGE, 0.0])})
        elif roll < 0.58:
            p['crouch'] = not p['crouch']
            ops.append({'op': 'crouch', 'eid': eid, 'on': p['crouch']})
        elif roll < 0.62:
            p['hide'] = not p['hide']
            ops.append({'op': 'hide', 'eid': eid, 'on': p['hide']})
        elif roll < 0.65:
            p['spectator'] = not p['spectator']
            ops.append({'op': 'spectator', 'eid': eid, 'on': p['spectator']})
        elif roll < 0.67:
            ops.append({'op': 'invisible', 'eid': eid, 'on': rng.random() < 0.5})
        elif roll < 0.69:
            other = rng.choice(list(players))
            if other != eid and (eid, other) not in passengers:
                passengers.add((eid, other))
                ops.append({'op': 'passenger', 'source': eid, 'receiver': other})
        elif roll < 0.74:
            icon = {'op': 'icon', 'eid': eid, 'style': rng.choice(STYLES)}
            color = rng.choice(COLORS)
            if color is not None:
                icon['color'] = color
            ops.append(icon)
        elif roll < 0.80 and p['joined']:
            dim = 1 - p['dim']
            p['dim'] = dim
            ops.append({'op': 'dimension', 'eid': eid, 'to': dim})
        elif roll < 0.85 and p['joined']:
            ops.append({'op': 'respawn', 'eid': eid})
        elif roll < 0.88 and p['joined']:
            ops.append({'op': 'leave', 'eid': eid})
            p['joined'] = False
        elif roll < 0.93 and not p['joined']:
            dim = 0 if rng.random() < 0.85 else 1
            ops.append({'op': 'join', 'eid': eid, 'dim': dim})
            p['joined'] = True
            p['dim'] = dim
        elif roll < 0.96:
            locator = not locator
            ops.append({'op': 'gamerule', 'on': locator})
    ops.append({'op': 'tick'})
    ops.append({'op': 'tick'})
    return {'ops': ops}


def cases(count, seed):
    rng = random.Random(seed)
    return [case(rng) for _ in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/waypoint-parity)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'waypoint-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('waypoint-parity', 'VanillaWaypointOracle', 'waypoint', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaWaypointOracle / parity-probe waypoint (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    passed = len(generated) - len(differing)
    packets = sum(1 for block in left for line in block if line and line[0] != 'tick' and not line.startswith('error'))
    print(f'{passed}/{len(generated)} compared cases match ({packets} oracle packets, {len(differing)} differing cases)')
    return 1 if differing else 0


if __name__ == '__main__':
    raise SystemExit(main())
