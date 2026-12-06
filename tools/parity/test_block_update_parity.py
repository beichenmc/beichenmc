#!/usr/bin/env python3
"""Compare vanilla updateShape and neighborChanged with beichen-world, state by state.

derived from horizon-rust/horizon tools/test_block_update_parity.py at ce5086e, MIT

Every block state is put at the origin of a random neighbourhood; `shape` cases
call `BlockState.updateShape` for one direction with a (consistent) neighbour
state and compare the resulting state, requested scheduled ticks and side
effects; `neighbor` cases call `handleNeighborChanged` from one direction. Every
third case (n % 3 == 2) is a `neighbor` case, like Horizon's generator.

    tools/parity/test_block_update_parity.py --count 2000
    tools/parity/test_block_update_parity.py --only stone --count 200
"""
import random

try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h


def cases(facts, count, seed, only):
    rng = random.Random(seed)
    pool = h.state_pool(facts, only)
    air = facts.defaults['minecraft:air']
    for n in range(count):
        state = pool[n % len(pool)]
        direction = rng.randrange(6)
        cells = facts.cells(rng, state)
        case = {**h.environment(rng), 'pos': [0, 0, 0], 'dir': direction}
        dx, dy, dz = h.DIRS[direction]
        if n % 3 == 2:
            case['mode'] = 'neighbor'
            case['from'] = [dx, dy, dz]
        else:
            case['mode'] = 'shape'
        neighbour = facts.neighbour(rng, state)
        neighbour = air if neighbour is None else neighbour
        h.put(cells, (dx, dy, dz), neighbour)
        case['neighbor'] = neighbour
        case['cells'] = cells
        yield case


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaBlockUpdateOracle', probe='block_update')
    args = parser.parse_args()
    facts = h.load_facts()
    differing = h.execute('block-update-parity',
                          list(cases(facts, args.count, args.seed, args.only)), args, facts)
    h.finish(differing)


if __name__ == '__main__':
    main()
