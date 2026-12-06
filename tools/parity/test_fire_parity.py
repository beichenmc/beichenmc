#!/usr/bin/env python3
"""Compare vanilla fire ticks with beichen-world, tick by tick.

A sibling of test_fluid_parity: the same headless level and `run` cases, with terrain that burns. The floor is stone,
netherrack, magma, soul sand or bedrock; the fuel is planks, logs, leaves, wool, carpets, grass, TNT, bookshelves
and waterlogged slabs. A script lights it the way players do: flint and steel or a fire charge (`set`, flags 11, the
state `BaseFireBlock.getState` gives), soul fire on a soul base, or a lava random tick next to fuel (`rtick`).
Then the scheduled ticks run forward (`full`, with the cells, queued ticks and side effects of every tick), and
sometimes a neighbour is broken or replaced (`set`). The flammability table is read from `FireBlock.bootStrap` in the
pinned tree, not copied.

    tools/parity/test_fire_parity.py --count 300 --seed 7
    tools/parity/test_fire_parity.py --count 300 --seed 7 --dimension end
"""
import random
import re

try:
    from . import block_update_harness as h, pin
    from .test_fluid_parity import EXTENT, NETHER_LIFT, Pool
except ImportError:
    import block_update_harness as h
    import pin
    from test_fluid_parity import EXTENT, NETHER_LIFT, Pool

DIMENSIONS = {'overworld': 'minecraft:overworld', 'nether': 'minecraft:the_nether', 'end': 'minecraft:the_end'}

COLOURS = ['white', 'orange', 'magenta', 'light_blue', 'yellow', 'lime', 'pink', 'gray', 'light_gray', 'cyan',
           'purple', 'blue', 'brown', 'green', 'red', 'black']

# Floors: what fire sits on. Netherrack and magma are infiniburn everywhere, bedrock only in the End
# (`#minecraft:infiniburn_end`), and soul sand and soul soil take soul fire.
FLOOR = ['stone', 'cobblestone', 'dirt', 'gravel', 'netherrack', 'magma_block', 'soul_sand', 'soul_soil', 'bedrock',
         'obsidian', 'grass_block', 'coarse_dirt']
SOUL_BASE = ['soul_sand', 'soul_soil']
INERT = ['stone', 'dirt', 'cobblestone', 'gravel', 'sand', 'glass', 'iron_block', 'obsidian', 'packed_ice', 'netherrack',
         'magma_block', 'soul_sand', 'soul_soil', 'bedrock', 'tuff']
FUEL = ['oak_planks', 'spruce_planks', 'oak_log', 'stripped_oak_log', 'oak_wood', 'oak_leaves', 'spruce_leaves',
        'birch_leaves', 'oak_fence', 'oak_stairs', 'oak_slab', 'bookshelf', 'white_wool', 'red_wool', 'white_carpet',
        'red_carpet', 'hay_block', 'tnt', 'bamboo_block', 'dead_bush', 'short_grass', 'fern', 'tall_grass', 'vine',
        'coal_block', 'scaffolding', 'bamboo', 'azalea_leaves', 'dried_kelp_block', 'pale_moss_block', 'sweet_berry_bush']
WATERLOGGABLE_FUEL = ['oak_slab', 'oak_stairs', 'oak_fence']
PLANTS = ['short_grass', 'fern', 'tall_grass', 'dead_bush', 'vine']
# Blocks with a sturdy top face, for the placement face flags (`FireBlock.getStateForPlacement`).
STURDY = set(FLOOR) | set(INERT) | {'oak_planks', 'oak_log', 'oak_wood', 'hay_block', 'tnt', 'bookshelf', 'coal_block',
                                    'bamboo_block', 'dried_kelp_block', 'pale_moss_block'}
FACES = [('north', (0, 0, -1)), ('south', (0, 0, 1)), ('west', (-1, 0, 0)), ('east', (1, 0, 0)), ('up', (0, 1, 0))]
NEIGHBOURS = [(0, -1, 0), (0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)]

KINDS = ['flint', 'soul', 'lava', 'spread']


def flammable_table(tree):
    """`{name: (ignite, burn)}` from `FireBlock.bootStrap` in the pinned tree: `setFlammable` and the `forEach` groups."""
    text = (tree / 'src/FireBlock').read_text(encoding='utf-8')
    table = {}
    for block, ignite, burn in re.findall(r'setFlammable\(Blocks\.(\w+), (\d+), (\d+)\)', text):
        table['minecraft:' + block.lower()] = (int(ignite), int(burn))
    for group, ignite, burn in re.findall(r'Blocks\.(\w+)\.forEach\(block -> fire\.setFlammable\(block, (\d+), (\d+)\)\)', text):
        for colour in COLOURS:
            table[f'minecraft:{colour}_{group.lower()}'] = (int(ignite), int(burn))
    return table


def lift(case, dimension):
    """`case` moved into `dimension`: the nether and the End sit above the fixture's floor at y=0."""
    if dimension == 'overworld':
        return case
    case['dimension'] = DIMENSIONS[dimension]
    case['cells'] = [[x, y + NETHER_LIFT, z, s] for x, y, z, s in case['cells']]
    case['pos'] = [case['pos'][0], case['pos'][1] + NETHER_LIFT, case['pos'][2]]
    for op in case['ops']:
        if 'pos' in op:
            op['pos'] = [op['pos'][0], op['pos'][1] + NETHER_LIFT, op['pos'][2]]
    return case


def offset(pos, delta):
    return (pos[0] + delta[0], pos[1] + delta[1], pos[2] + delta[2])


class Burning:
    """The fire view of the pinned states: flammability by block name, and the fire states a player places."""

    def __init__(self, facts, pool, table):
        self.facts = facts
        self.pool = pool
        self.table = table

    def name(self, index):
        return self.facts.states[index][0]

    def ignite(self, index):
        """`FireBlock.getIgniteOdds(BlockState)`: 0 when waterlogged."""
        if self.facts.states[index][4].get('properties', {}).get('waterlogged') == 'true':
            return 0
        return self.table.get(self.name(index), (0, 0))[0]

    def can_burn(self, index):
        """`FireBlock.canBurn`, which `SoulFireBlock` overrides to true."""
        return self.name(index) == 'minecraft:soul_fire' or self.ignite(index) > 0

    def sturdy_up(self, index):
        return self.name(index).removeprefix('minecraft:') in STURDY

    def placement(self, rng, cells, pos):
        """`BaseFireBlock.getState` at `pos`: soul fire on a soul base, else age-0 fire with the face flags."""
        below = cells.get(offset(pos, (0, -1, 0)))
        if below is not None and self.name(below) in ['minecraft:' + n for n in SOUL_BASE]:
            return self.pool.named(rng, 'minecraft:soul_fire')
        flags = {prop: 'false' for prop, _ in FACES}
        if below is None or not (self.can_burn(below) or self.sturdy_up(below)):
            for prop, delta in FACES:
                neighbour = cells.get(offset(pos, delta))
                flags[prop] = 'true' if neighbour is not None and self.can_burn(neighbour) else 'false'
        return self.pool.named(rng, 'minecraft:fire', age='0', **flags)


def terrain(rng, pool):
    """`{(x, y, z): state}` for the region: a floor, fuel and inert blocks, waterlogged fuel, fluid and air."""
    cells = {}
    for x in range(-EXTENT, EXTENT + 1):
        for z in range(-EXTENT, EXTENT + 1):
            for y in range(-2, 3):
                roll = rng.random()
                state = None
                if y == -2:
                    state = pool.named(rng, 'minecraft:' + rng.choice(FLOOR))
                elif y == -1:
                    if roll < 0.12:
                        continue
                    if roll < 0.55:
                        state = pool.named(rng, 'minecraft:' + rng.choice(FLOOR + INERT))
                    elif roll < 0.85:
                        state = pool.named(rng, 'minecraft:' + rng.choice(FUEL))
                    elif roll < 0.92:
                        state = pool.named(rng, 'minecraft:' + rng.choice(WATERLOGGABLE_FUEL), waterlogged='true')
                    else:
                        state = pool.fluid(rng)
                elif y == 0:
                    if roll < 0.35:
                        state = pool.named(rng, 'minecraft:' + rng.choice(FUEL))
                    elif roll < 0.45:
                        state = pool.named(rng, 'minecraft:' + rng.choice(PLANTS))
                    elif roll < 0.70:
                        state = pool.named(rng, 'minecraft:' + rng.choice(INERT))
                    elif roll < 0.76:
                        state = pool.fluid(rng)
                else:
                    if roll < 0.20:
                        state = pool.named(rng, 'minecraft:' + rng.choice(FUEL))
                    elif roll < 0.28:
                        state = pool.named(rng, 'minecraft:' + rng.choice(INERT))
                if state is not None:
                    cells[(x, y, z)] = state
    return cells


def region_pos(rng, y=None):
    return [rng.randint(-EXTENT, EXTENT), rng.randint(0, 1) if y is None else y, rng.randint(-EXTENT, EXTENT)]


def cases(facts, count, seed, only, dimension, tree):
    rng = random.Random(seed)
    pool = Pool(facts)
    burning = Burning(facts, pool, flammable_table(tree))
    air = facts.defaults['minecraft:air']
    origin = [0, 0, 0]
    n = 0
    while n < count:
        kind = rng.choice(KINDS)
        if only and only not in kind:
            continue
        cells = terrain(rng, pool)
        cells.pop(tuple(origin), None)
        ops = []
        if kind == 'soul':
            # Soul fire at the origin, on a soul base below it.
            cells[(0, -1, 0)] = pool.named(rng, 'minecraft:' + rng.choice(SOUL_BASE))
            ops.append({'op': 'set', 'pos': origin, 'state': pool.named(rng, 'minecraft:soul_fire'), 'flags': 11})
        elif kind == 'lava':
            at = region_pos(rng, 0) if rng.random() < 0.5 else origin
            ops.append({'op': 'set', 'pos': at, 'state': pool.fluid(rng, 'minecraft:lava', source=True), 'flags': 3})
        elif kind == 'spread':
            # Fire where it cannot survive (no fuel or sturdy block around it): `BaseFireBlock.onPlace` pops it.
            at = region_pos(rng, 1)
            for delta in [(0, 0, 0)] + NEIGHBOURS:
                cells.pop(offset(tuple(at), delta), None)
            ops.append({'op': 'set', 'pos': at, 'state': pool.named(rng, 'minecraft:fire', age='0', north='false',
                                                                   south='false', west='false', east='false',
                                                                   up='false'), 'flags': 11})
        else:
            at = origin if rng.random() < 0.5 else region_pos(rng)
            state = burning.placement(rng, cells, tuple(at))
            if state is not None:
                ops.append({'op': 'set', 'pos': at, 'state': state, 'flags': 11})
        ops.append({'op': 'full', 'n': rng.randint(8, 60), 'snap': True, 'fx': True})
        for _ in range(rng.randint(0, 2)):
            roll = rng.random()
            target = region_pos(rng)
            if roll < 0.3:
                state = pool.named(rng, 'minecraft:' + rng.choice(FUEL)) or air
            elif roll < 0.55:
                state = air
            elif roll < 0.8:
                state = burning.placement(rng, cells, tuple(target))
            else:
                state = pool.fluid(rng, 'minecraft:lava', source=True)
            if state is not None:
                ops.append({'op': 'set', 'pos': target, 'state': state, 'flags': 3})
            ops.append({'op': 'full', 'n': rng.randint(4, 40), 'snap': True, 'fx': True})
        if kind == 'lava' or rng.random() < 0.2:
            ops.append({'op': 'rtick', 'pos': region_pos(rng), 'n': rng.randint(1, 30)})
            ops.append({'op': 'full', 'n': rng.randint(2, 20), 'snap': True, 'fx': True})
        listed = [[x, y, z, s] for (x, y, z), s in cells.items()]
        listed = [cell for cell in listed if cell[:3] != origin] + [[*origin, air]]
        group = f'fire {kind}' + ('' if dimension == 'overworld' else f' ({dimension})')
        case = {**h.environment(rng), 'pos': origin, 'mode': 'run', 'cells': listed, 'ops': ops, 'group': group}
        yield lift(case, dimension)
        n += 1


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaBlockUpdateOracle', probe='block_update')
    parser.add_argument('--dimension', choices=sorted(DIMENSIONS), default='overworld',
                        help='overworld; the nether (infiniburn_nether); the End (infiniburn_end, bedrock too)')
    args = parser.parse_args()
    facts = h.load_facts()
    tree = pin.tree(pin.target())
    differing = h.execute('fire-parity', list(cases(facts, args.count, args.seed, args.only, args.dimension, tree)),
                          args, facts, group=lambda case: case['group'], unit='fire scenarios')
    h.finish(differing)


if __name__ == '__main__':
    main()
