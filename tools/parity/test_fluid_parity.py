#!/usr/bin/env python3
"""Compare vanilla fluid ticks with beichen-world, tick by tick.

Each case is one `run` case of the block update harness, on the same headless level. Random terrain of solids,
waterlogged blocks, replaceable plants, holes and fluid cells surrounds the origin; then a script places or removes a
source (`set`), runs the scheduled ticks, block events and pistons for N game ticks (`full` with `snap` and `fx`: after
each tick, the changed cells, the queued scheduled ticks and the sounds, level events and game events since the last
tick are printed), and random-ticks a position (`rtick`: `LavaFluid.randomTick` for lava, which ignites flammables).
Both sides run through `parity-probe block_update`, so each tick's cells, scheduled ticks and side effects are compared.

    tools/parity/test_fluid_parity.py --count 300 --seed 7
    tools/parity/test_fluid_parity.py --count 300 --seed 7 --only lava
"""
import random

try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

# Solids that flow water and lava stop at, or are destroyed by (replaceable plants).
SOLIDS = ['stone', 'cobblestone', 'dirt', 'sand', 'gravel', 'glass', 'oak_planks', 'obsidian', 'packed_ice',
          'blue_ice', 'soul_sand', 'netherrack', 'iron_block', 'magma_block', 'basalt', 'oak_log', 'oak_leaves',
          'bedrock', 'mud', 'tuff']
WATERLOGGABLE = ['oak_slab', 'oak_stairs', 'oak_fence', 'iron_bars', 'chain', 'glass_pane', 'oak_trapdoor', 'lantern',
                 'campfire', 'copper_block_slab']
PLANTS = ['short_grass', 'fern', 'tall_grass', 'dead_bush', 'seagrass', 'tall_seagrass', 'torch', 'redstone_wire',
          'vine', 'sugar_cane', 'kelp', 'fire']
FLUIDS = ['minecraft:water', 'minecraft:lava']
EXTENT = 4


class Pool:
    """States of the pinned release, by block name and property values."""

    def __init__(self, facts):
        self.facts = facts

    def named(self, rng, name, **want):
        """A random state of block `name` whose properties include `want` (`None` when the release lacks it)."""
        options = []
        for index in self.facts.by_block.get(name, []):
            props = self.facts.states[index][4].get('properties', {})
            if all(props.get(key) == value for key, value in want.items()):
                options.append(index)
        return rng.choice(options) if options else None

    def solid(self, rng):
        roll = rng.random()
        if roll < 0.12:
            name = rng.choice(WATERLOGGABLE)
            state = self.named(rng, 'minecraft:' + name, waterlogged='true')
            if state is not None:
                return state
        for _ in range(8):
            state = self.named(rng, 'minecraft:' + rng.choice(SOLIDS))
            if state is not None:
                return state
        return None

    def plant(self, rng):
        for _ in range(8):
            state = self.named(rng, 'minecraft:' + rng.choice(PLANTS))
            if state is not None:
                return state
        return None

    def fluid(self, rng, kind=None, source=None):
        """A water or lava state; `source` picks level 0, otherwise any flow level 1-15."""
        name = kind or rng.choice(FLUIDS)
        if source is None:
            source = rng.random() < 0.5
        level = '0' if source else str(rng.randrange(1, 16))
        return self.named(rng, name, level=level)


def terrain(rng, pool):
    cells = []
    for x in range(-EXTENT, EXTENT + 1):
        for z in range(-EXTENT, EXTENT + 1):
            for y in range(-2, 3):
                roll = rng.random()
                if y == -1:
                    if roll < 0.12:
                        continue
                    state = pool.fluid(rng) if roll < 0.2 else pool.solid(rng)
                elif y == -2:
                    state = pool.solid(rng)
                else:
                    if roll < 0.22:
                        state = pool.solid(rng)
                    elif roll < 0.30:
                        state = pool.plant(rng) if y == 0 else None
                    elif roll < 0.36:
                        state = pool.fluid(rng)
                    else:
                        state = None
                if state is not None:
                    cells.append([x, y, z, state])
    return cells


def region_pos(rng):
    return [rng.randint(-EXTENT, EXTENT), rng.randint(-1, 1), rng.randint(-EXTENT, EXTENT)]


# The nether's floor is y=0 and its fast lava is `ultraWarm` (drop-off 1, delay 10). The fixture terrain sits around
# y=0, so the nether mode lifts every position by this much into the nether's height range.
NETHER_LIFT = 64


def to_nether(case):
    case['dimension'] = 'minecraft:the_nether'
    case['cells'] = [[x, y + NETHER_LIFT, z, s] for x, y, z, s in case['cells']]
    case['pos'] = [case['pos'][0], case['pos'][1] + NETHER_LIFT, case['pos'][2]]
    for op in case['ops']:
        if 'pos' in op:
            op['pos'] = [op['pos'][0], op['pos'][1] + NETHER_LIFT, op['pos'][2]]
    return case


def cases(facts, count, seed, only, nether=False):
    rng = random.Random(seed)
    pool = Pool(facts)
    air = facts.defaults['minecraft:air']
    n = 0
    while n < count:
        kind = rng.choice(FLUIDS)
        if only and only not in kind:
            continue
        if n % 4 == 3:
            # A flow started from a random cell: spreads without a placed source.
            source = None
        else:
            source = pool.fluid(rng, kind, source=True)
        cells = terrain(rng, pool)
        origin = [0, 0, 0]
        # The origin cell is always listed (air when the terrain leaves it empty), so the report can name it.
        cells = [cell for cell in cells if cell[:3] != origin] + [[*origin, air]]
        ops = []
        if source is not None:
            ops.append({'op': 'set', 'pos': origin, 'state': source, 'flags': 3})
        ops.append({'op': 'full', 'n': rng.randint(8, 60), 'snap': True, 'fx': True})
        for _ in range(rng.randint(0, 2)):
            roll = rng.random()
            at = region_pos(rng)
            if roll < 0.4:
                state = pool.fluid(rng, rng.choice(FLUIDS), source=True)
            elif roll < 0.7:
                state = air
            else:
                state = pool.solid(rng) or air
            if state is not None:
                ops.append({'op': 'set', 'pos': at, 'state': state, 'flags': 3})
            ops.append({'op': 'full', 'n': rng.randint(4, 40), 'snap': True, 'fx': True})
        ignite = kind == 'minecraft:lava' and rng.random() < 0.5
        if ignite:
            ops.append({'op': 'rtick', 'pos': region_pos(rng), 'n': rng.randint(1, 30)})
            ops.append({'op': 'full', 'n': rng.randint(2, 20), 'snap': True, 'fx': True})
        group = ('lava' if kind == 'minecraft:lava' else 'water') + ('+ignite' if ignite else '')
        if source is None:
            group += ' (no source)'
        if nether:
            group += ' (nether)'
        case = {**h.environment(rng), 'pos': origin, 'mode': 'run', 'cells': cells, 'ops': ops, 'group': group}
        yield to_nether(case) if nether else case
        n += 1


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaBlockUpdateOracle', probe='block_update')
    parser.add_argument('--nether', action='store_true',
                        help='the nether: fast lava (ultraWarm), terrain lifted to y=64')
    args = parser.parse_args()
    facts = h.load_facts()
    differing = h.execute('fluid-parity', list(cases(facts, args.count, args.seed, args.only, args.nether)), args, facts,
                          group=lambda case: case['group'], unit='fluid scenarios')
    h.finish(differing)


if __name__ == '__main__':
    main()
