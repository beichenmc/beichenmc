#!/usr/bin/env python3
"""Compare block item placement (`BlockItem.useOn`) with vanilla, case by case.

Every case clicks one block of a random neighbourhood with one block item: the clicked face, the hit point on that face
(the cursor's components, slab and stair halves, door hinges), the placer's yaw and pitch, sneaking, creative mode, the
placer's position (its box obstructs placements) and the stack size. The oracle (`VanillaPlaceOracle`) runs vanilla's
`BlockItem.useOn` on a headless level; `parity-probe place` runs the server's placement path on the same input. The
diff covers the result (placed or refused), the stack left after the use, every cell it changed (the placed block and
the neighbours its update reached), the scheduled ticks and the RNG fingerprint.

Sounds (`S`) are ignored by default: the probe does not model the packet the server sends for them. Names that are not
block items (`redstone_wire` is a block, its item is `redstone`) are oracle errors and are skipped.

    tools/parity/test_place_parity.py --count 3000 --seed 7
    tools/parity/test_place_parity.py --only oak_slab --count 200
"""
import json
import random
from pathlib import Path

try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

# Vanilla `Direction` 3D data order: DOWN, UP, NORTH, SOUTH, WEST, EAST; (axis, positive?) of each face.
FACE_AXIS = [(1, False), (1, True), (2, False), (2, True), (0, False), (0, True)]
# Hit coordinates that sit on the boundaries the slab, stair and door rules compare against.
EDGE_VALUES = [0.0, 0.25, 0.5, 0.75, 1.0]
# Blocks that replace themselves or another block on a click (plants, snow, water, grass).
REPLACEABLE = ['minecraft:water', 'minecraft:lava', 'minecraft:snow', 'minecraft:short_grass', 'minecraft:tall_grass',
               'minecraft:fern', 'minecraft:dead_bush', 'minecraft:snow_block', 'minecraft:grass_block', 'minecraft:stone']


def clicked_state(rng, facts, item_block):
    """The clicked cell: air, the item's own block (slabs, snow, candles), a replaceable block, or any block."""
    roll = rng.random()
    if roll < 0.25:
        return facts.defaults['minecraft:air']
    if roll < 0.40 and item_block in facts.by_block:
        return rng.choice(facts.by_block[item_block])
    if roll < 0.55:
        names = [name for name in REPLACEABLE if name in facts.by_block]
        return rng.choice(facts.by_block[rng.choice(names)])
    return rng.choice(facts.by_block[rng.choice(facts.names)])


def cursor_for(rng, face):
    """The hit location relative to the clicked cell: on the clicked face, anywhere on it, or on a boundary value."""
    axis, positive = FACE_AXIS[face]
    if rng.random() < 0.3:
        cursor = [rng.choice(EDGE_VALUES) for _ in range(3)]
    else:
        cursor = [rng.random() for _ in range(3)]
    cursor[axis] = 1.0 if positive else 0.0
    return cursor


def cases(facts, count, seed, only):
    rng = random.Random(seed)
    # Keep terrain, items and clicks bit-identical to earlier recorded seeds.
    permissions = random.Random(f'place-permission:{seed}')
    names = [name for name in facts.names if name.startswith('minecraft:') and (not only or only in name)]
    # Only block items can place; the facts export lists block ids whose
    # same-named item is a `BlockItem`. Cycling the rest (`air`, fluids,
    # portals) made every such case an oracle error by construction.
    try:
        block_items = set(json.loads((Path(h.oracle.resources()) / 'facts.json').read_text(encoding='utf-8')).get('block_items', []))
    except Exception:
        block_items = set()
    if block_items:
        names = [name for name in names if name in block_items]
    if not names:
        raise SystemExit(f'no block item matches {only!r}')
    for n in range(count):
        item = names[n % len(names)]
        face = rng.randrange(6)
        origin = clicked_state(rng, facts, item)
        case = {**h.environment(rng), 'mode': 'place', 'item': item, 'pos': [0, 0, 0], 'hit': [0, 0, 0], 'face': face}
        case['cursor'] = cursor_for(rng, face)
        case['inside'] = rng.random() < 0.1
        case['yaw'] = round(rng.uniform(-180.0, 180.0), 3)
        if rng.random() < 0.5:
            case['pitch'] = round(rng.uniform(-90.0, 90.0), 3)
        else:
            case['pitch'] = round(rng.choice([-1, 1]) * rng.uniform(45.0, 90.0), 3)
        case['sneak'] = rng.random() < 0.2
        case['creative'] = rng.random() < 0.1
        # The placer's gamemaster permission (`Player.canUseGameMasterBlocks`
        # also needs creative); without it the game-master blocks refuse.
        case['op'] = permissions.getrandbits(1) == 1
        case['count'] = rng.randint(1, 64)
        # The placer stands near the clicked block about half the time, so its box can obstruct the placement.
        if rng.random() < 0.5:
            case['player'] = [round(rng.uniform(-1.5, 2.5), 3), round(rng.uniform(-1.0, 2.5), 3), round(rng.uniform(-1.5, 2.5), 3)]
        else:
            case['player'] = [round(rng.uniform(4.0, 9.0), 3), round(rng.uniform(0.0, 3.0), 3), round(rng.uniform(4.0, 9.0), 3)]
        # `Facts.cells` starts with the clicked cell at the origin.
        case['cells'] = facts.cells(rng, origin)
        yield case


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaPlaceOracle', probe='place', ignore='S')
    args = parser.parse_args()
    facts = h.load_facts()
    differing = h.execute('place-parity',
                          list(cases(facts, args.count, args.seed, args.only)), args, facts,
                          group=lambda case: case['item'], unit='items')
    h.finish(differing)


if __name__ == '__main__':
    main()
