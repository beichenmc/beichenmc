#!/usr/bin/env python3
"""Compare vanilla redstone circuits with beichen-world, tick by tick.

derived from horizon-rust/horizon tools/test_redstone_parity.py at ce5086e, MIT

A small floor carries randomly placed redstone components (wire, repeaters,
comparators, torches, observers, pistons, lamps, rails, plates, buttons...). A
power source is placed and later removed through `Level.setBlock`, and the
scheduled-tick queue is drained for 12 game ticks after each change. The block
changes and pending ticks after every tick (and the RNG fingerprint at the end)
must match. `run` mode is the only one that drains the queue, as in the oracle.

    tools/parity/test_redstone_parity.py --count 200
    tools/parity/test_redstone_parity.py --only torch --count 50
"""
import random
try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

COMPONENTS = [
    'redstone_wire', 'redstone_wire', 'redstone_wire', 'redstone_wire', 'repeater', 'repeater', 'comparator', 'redstone_torch',
    'redstone_wall_torch', 'observer', 'piston', 'sticky_piston', 'redstone_lamp', 'lever', 'stone_button', 'oak_button',
    'stone_pressure_plate', 'light_weighted_pressure_plate', 'heavy_weighted_pressure_plate', 'note_block', 'target', 'dropper', 'dispenser', 'hopper', 'rail', 'powered_rail', 'activator_rail',
    'detector_rail', 'oak_door', 'iron_door', 'oak_trapdoor', 'oak_fence_gate', 'tnt', 'slime_block', 'honey_block', 'stone',
    'redstone_block', 'daylight_detector', 'trapped_chest', 'copper_bulb', 'sculk_sensor', 'tripwire_hook', 'lectern',
    'oak_slab', 'iron_block', 'glass', 'crafter',
]


def components(facts, only):
    names = [n for n in ('minecraft:' + c for c in COMPONENTS)
             if n in facts.by_block and (not only or only in n)]
    if not names:
        raise SystemExit(f'no redstone component matches --only {only!r}')
    return names


def build(facts, rng, names):
    floor = facts.defaults['minecraft:stone']
    cells = []
    for x in range(-4, 5):
        for z in range(-4, 5):
            cells.append([x, -1, z, floor])
            if rng.random() < 0.5:
                name = rng.choice(names)
                states = facts.by_block[name]
                state = rng.choice(states)
                cells.append([x, 0, z, state])
                if rng.random() < 0.15:
                    cells.append([x, 1, z, rng.choice(facts.by_block[rng.choice(names)])])
    return cells


def cases(facts, count, seed, only):
    rng = random.Random(seed)
    names = components(facts, only)
    source = facts.defaults['minecraft:redstone_block']
    air = facts.defaults['minecraft:air']
    for n in range(count):
        cells = build(facts, rng, names)
        at = [rng.randrange(-4, 5), 0, rng.randrange(-4, 5)]
        cells = [c for c in cells if c[:3] != at]
        cells.append([*at, air])
        case = {**h.environment(rng), 'mode': 'run', 'pos': [0, -1, 0], 'cells': cells, 'ops': [
            {'op': 'set', 'pos': at, 'state': source, 'flags': 3},
            {'op': 'ticks', 'n': 12, 'snap': True},
            {'op': 'set', 'pos': at, 'state': air, 'flags': 3},
            {'op': 'ticks', 'n': 12, 'snap': True},
        ]}
        case.pop('raining', None)
        yield case


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaBlockUpdateOracle', probe='block_update')
    args = parser.parse_args()
    facts = h.load_facts()
    differing = h.execute('redstone-parity', list(cases(facts, args.count, args.seed, args.only)), args, facts)
    h.finish(differing)


if __name__ == '__main__':
    main()
