#!/usr/bin/env python3
"""Compare vanilla's Nether portal travel with beichen-world, case by case.

derived from horizon-rust/horizon tools/test_block_update_parity.py at ce5086e, MIT

Every case is built on two headless levels (an overworld and a nether, the
`VanillaBlockUpdateOracle` World): random terrain (ground layers, caves, lava
and water pools, open air), existing portals of both axes at random distances
(some partial, some on air as orphan POI records), an optional world border, and
the POI records of every portal block. The four modes:

- `find`: `PortalForcer.findClosestPortalPosition` from an approximate exit on one level;
- `create`: `PortalForcer.createPortal` from an approximate exit (the 3x4 scan, the
  scored candidates, the fallback platform, the border clamp) and the cells it writes;
- `dest`: `NetherPortalBlock.getPortalDestination` for an entity at a portal block
  (the teleport scale, the exit search or creation, the entry offset, the exit
  rectangle, `PortalShape.findCollisionFreePosition`, the exit rotation and the
  relative flags), plus the cells the destination level changed;
- `wait`: `NetherPortalBlock.getPortalTransitionTime` for a player (creative or
  survival, invulnerable or not): 1 or 80 ticks under the default gamerules.

    tools/parity/test_portal_parity.py --count 400 --seed 7
"""
import random

try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

# Entity types the portal cases stand in a portal, with `Entity.getDimensions` (standing pose).
ENTITIES = [
    ('minecraft:zombie', 0.6, 1.95),
    ('minecraft:pig', 0.9, 0.9),
    ('minecraft:cow', 0.9, 1.4),
    ('minecraft:item', 0.25, 0.25),
]

OVERWORLD = 'minecraft:overworld'
NETHER = 'minecraft:the_nether'
# Chunks each side of the origin that the probe loads (`build_level`'s `chunks`): the overworld search reads
# POI records out to 128 blocks, so the destination's approximate exit must stay inside what the probe holds.
CHUNKS = 8
TERRAIN_REACH = 24  # half-width of the generated terrain, blocks
PLAYER_REACH = 40   # entity and approximate exit reach, blocks


class Blocks:
    """State ids of the release by name, read from the oracle's facts (`facts.json`)."""

    def __init__(self, facts):
        self.facts = facts
        self.air = facts.defaults['minecraft:air']

    def default(self, name):
        return self.facts.defaults[f'minecraft:{name}']

    def portal(self, axis):
        for index in self.facts.by_block['minecraft:nether_portal']:
            if f'axis={axis}' in self.facts.describe(index):
                return index
        raise SystemExit(f'no nether_portal state with axis={axis}')


def terrain(rng, blocks, dim):
    """Cells of one level: `[x, y, z, state]` for the non-air blocks of the generated terrain."""
    overworld = dim == OVERWORLD
    base = rng.randrange(52, 72) if overworld else rng.randrange(26, 44)
    cells = {}

    def put(x, y, z, state):
        cells[(x, y, z)] = state

    stone = blocks.default('netherrack' if not overworld else 'stone')
    fill = blocks.default('lava') if not overworld else blocks.default('stone')
    lake = blocks.default('lava') if rng.random() < 0.5 else blocks.default('water')
    # Ground columns: two layers, with holes (open air) and caves (the second layer missing), and a few pillars.
    for x in range(-TERRAIN_REACH, TERRAIN_REACH + 1):
        for z in range(-TERRAIN_REACH, TERRAIN_REACH + 1):
            roll = rng.random()
            if roll < 0.06:
                continue  # open air column
            top = base + (rng.randrange(1, 4) if roll > 0.93 else 0)
            put(x, top, z, blocks.default('oak_planks') if rng.random() < 0.1 else stone)
            if rng.random() > 0.2:
                put(x, top - 1, z, stone)
            if rng.random() < 0.1:
                put(x, top - 2, z, blocks.default('obsidian'))
    # Pools: a lake of lava or water over the ground, and a few loose blocks above it.
    cx, cz, r = rng.randrange(-16, 17), rng.randrange(-16, 17), rng.randrange(1, 5)
    for x in range(cx - r, cx + r + 1):
        for z in range(cz - r, cz + r + 1):
            if (x - cx) ** 2 + (z - cz) ** 2 <= r * r and (x, base, z) not in cells:
                put(x, base, z, lake)
    for _ in range(rng.randrange(0, 12)):
        put(rng.randrange(-TERRAIN_REACH, TERRAIN_REACH + 1), base + rng.randrange(1, 6),
            rng.randrange(-TERRAIN_REACH, TERRAIN_REACH + 1), blocks.default('glass') if rng.random() < 0.5 else fill)
    return cells


def portals(rng, blocks, cells, dim):
    """Existing portals: a random framed or partial portal at a random spot, plus orphan POI records on air."""
    pois = []
    overworld = dim == OVERWORLD
    for _ in range(rng.randrange(0, 4)):
        axis = rng.choice(['x', 'z'])
        x = rng.randrange(-TERRAIN_REACH, TERRAIN_REACH - 1)
        z = rng.randrange(-TERRAIN_REACH, TERRAIN_REACH - 1)
        y = rng.randrange(40, 90) if overworld else rng.randrange(20, 60)
        if rng.random() < 0.6:
            obsidian = blocks.default('obsidian')
            for w in range(-1, 3):
                for hgt in range(-1, 4):
                    if w in (-1, 2) or hgt in (-1, 3):
                        dx, dz = (w, 0) if axis == 'x' else (0, w)
                        cells[(x + dx, y + hgt, z + dz)] = obsidian
        for w in range(2):
            for hgt in range(3):
                if rng.random() < 0.85:
                    dx, dz = (w, 0) if axis == 'x' else (0, w)
                    cells[(x + dx, y + hgt, z + dz)] = blocks.portal(axis)
    for _ in range(rng.randrange(0, 3)):
        pois.append([rng.randrange(-TERRAIN_REACH, TERRAIN_REACH), rng.randrange(20, 90), rng.randrange(-TERRAIN_REACH, TERRAIN_REACH)])
    return pois


def level(rng, blocks, dim):
    cells = terrain(rng, blocks, dim)
    pois = portals(rng, blocks, cells, dim)
    spec = {'cells': [[x, y, z, s] for (x, y, z), s in sorted(cells.items())], 'pois': pois}
    if rng.random() < 0.25:
        size = rng.choice([8, 24, 60, 160])
        spec['border'] = [rng.randrange(-10, 11), rng.randrange(-10, 11), size]
    return spec, cells


def y_range(dim):
    return (-64, 319) if dim == OVERWORLD else (0, 127)


def point(rng, dim, reach):
    low, high = y_range(dim)
    return [rng.randint(-reach, reach), rng.randint(low, high), rng.randint(-reach, reach)]


def cases(facts, count, seed, only):
    rng = random.Random(seed)
    blocks = Blocks(facts)
    for n in range(count):
        if only and only not in ('find', 'create', 'dest', 'wait'):
            raise SystemExit(f'--only takes a mode: find, create, dest or wait, not {only}')
        mode = only or ['find', 'find', 'create', 'dest', 'dest', 'wait'][n % 6]
        ow, ow_cells = level(rng, blocks, OVERWORLD)
        ne, ne_cells = level(rng, blocks, NETHER)
        case = {'seed': rng.randrange(1 << 40), 'time': 0, 'mode': mode, 'chunks': CHUNKS,
                'overworld': ow, 'nether': ne}
        if mode in ('find', 'create'):
            dim = rng.choice([OVERWORLD, NETHER])
            case['level'] = dim
            # The approximate exit the probe and the oracle both start from: a point in the destination's reach.
            case['approx'] = point(rng, dim, PLAYER_REACH)
            case['axis'] = rng.choice(['x', 'z'])
            cells = ow_cells if dim == OVERWORLD else ne_cells
            group = f'{mode} {dim}'
        elif mode == 'dest':
            src = rng.choice([OVERWORLD, NETHER])
            case['from'] = src
            cells = ow_cells if src == OVERWORLD else ne_cells
            portal_cells = [p for p, s in cells.items() if s in (blocks.portal('x'), blocks.portal('z'))]
            if portal_cells and rng.random() < 0.8:
                entry = list(rng.choice(sorted(portal_cells)))
            else:
                entry = point(rng, src, PLAYER_REACH)
            case['entry'] = entry
            name, width, height = rng.choice(ENTITIES)
            case['entity'] = name
            case['dims'] = [width, height]
            reach = PLAYER_REACH if src == OVERWORLD else 6
            case['at'] = [rng.uniform(-reach, reach) + 0.5,
                          rng.uniform(*y_range(src)) if rng.random() < 0.5 else entry[1] + rng.uniform(0, 2),
                          rng.uniform(-reach, reach) + 0.5]
            group = f'dest {src}'
        else:
            src = rng.choice([OVERWORLD, NETHER])
            case['from'] = src
            case['invulnerable'] = rng.random() < 0.5
            cells = ow_cells if src == OVERWORLD else ne_cells
            group = f'wait {src} invulnerable={case["invulnerable"]}'
        case['group'] = group
        # `describe_case` reads the cell at `pos` and the cell list: the origin is always a (air) cell there.
        case['cells'] = [[x, y, z, s] for (x, y, z), s in sorted(cells.items())] + [[0, 0, 0, blocks.air]]
        case['pos'] = [0, 0, 0]
        yield case


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaPortalOracle', probe='portal')
    parser.set_defaults(count=600)
    args = parser.parse_args()
    facts = h.load_facts()
    differing = h.execute('portal-parity', list(cases(facts, args.count, args.seed, args.only)), args, facts,
                          group=lambda case: case['group'], unit='portal cases')
    h.finish(differing)


if __name__ == '__main__':
    main()
