#!/usr/bin/env python3
"""Multi-tick redstone circuits, tick by tick: vanilla's tick loop against beichen-world.

derived from horizon-rust/horizon tools/redstone_diff.py at afa7e36, MIT

Horizon runs whole machines through the real tick loop of a client-driven vanilla server
(`tools/redstone_diff.py`, `RedstoneDiff`). The machines here are the same: the hand-built
circuits (`DEFAULT`, the `FIXED` diagnostics: observer lines, slime trains, repeater pulses,
comparator clocks, piston pushes and drags, pistons on floors of different shapes) and random
soups from the same generator and seeds. Each machine becomes one `run` case of the headless
oracle (`VanillaBlockUpdateOracle`): its floor is the case's cells, every `setblock` of the setup
and of the timed events is a `command` op (`/setblock` replace mode, with its neighbour ordering),
and every game tick is a `full` op (`ServerLevel.tick` without entities: scheduled ticks, block
events, moving pistons), followed by a `tick` snapshot of the cells that changed. The first tick
where the two timelines part is the difference.

Not compared: entities (the oracle has none) and client-only state. Random ticks and weather are off,
as in Horizon's `random_tick_speed 0` and `weather clear`.

    tools/parity/test_redstone_timing_parity.py                 # every hand-built circuit, 200 soups
    tools/parity/test_redstone_timing_parity.py --only piston --count 0
    tools/parity/test_redstone_timing_parity.py --ticks 12 --show 3
"""
import random
import zlib
from collections import Counter

try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

SIX = ['north', 'south', 'east', 'west', 'up', 'down']
FOUR = SIX[:4]
STONE = 'minecraft:stone'

# The circuits of tools/redstone_diff.py `DEFAULT` (a plain run) and `FIXED` (the diagnostics that narrowed
# the differences down). Machine coordinates are offsets from the machine's origin, which is (0, 0, 0) here.
DEFAULT = ['observer-line', 'piston-slime-train', 'torch-ring', 'repeater-pulse', 'comparator-clock',
           'observer-piston-bud', 'single-piston', 'single-sticky']
FIXED = DEFAULT + ['fl-row', 'fl-three', 'fl-five', 'fl-slab', 'slab-train-a', 'slab-train-b',
                   'slab-piston-slime-train', 'drag-1', 'drag-2', 'drag-3', 'drag-5', 'drag-7', 'drag-9',
                   'drag-10', 'drag-11', 'e-back-power', 'e-slime-floor', 'e-slime-air', 'e-slime-air-above',
                   'push-1', 'push-2', 'push-3', 'push-4', 'push-6', 'push-8', 'push-10', 'push-12', 'push-13',
                   'train-a', 'train-b', 'train-c', 'train-d', 'observer-chain', 'observer-clock',
                   'comparator-subtract-side', 'door-redstone', 'trapdoor-redstone', 'fence-gate-redstone',
                   'note-block-redstone', 'daylight-detector', 'target-power', 'comparator-chest',
                   'comparator-barrel', 'hopper-lock', 'dropper-trigger']


def component(rng):
    """One block state for a soup cell, as /setblock takes it (`component` in tools/redstone_diff.py)."""
    r = rng.random()
    table = [
        (0.38, lambda: 'air'),
        (0.10, lambda: 'redstone_wire'),
        (0.05, lambda: f'repeater[facing={rng.choice(FOUR)},delay={rng.randint(1, 4)}]'),
        (0.04, lambda: f'comparator[facing={rng.choice(FOUR)},mode={rng.choice(["compare", "subtract"])}]'),
        (0.03, lambda: 'redstone_torch'),
        (0.03, lambda: f'redstone_wall_torch[facing={rng.choice(FOUR)}]'),
        (0.06, lambda: f'observer[facing={rng.choice(SIX)}]'),
        (0.04, lambda: f'piston[facing={rng.choice(SIX)}]'),
        (0.04, lambda: f'sticky_piston[facing={rng.choice(SIX)}]'),
        (0.07, lambda: 'stone'),
        (0.03, lambda: 'slime_block'),
        (0.02, lambda: 'honey_block'),
        (0.02, lambda: 'glass'),
        (0.02, lambda: 'redstone_block'),
        (0.02, lambda: 'redstone_lamp'),
        (0.02, lambda: f'lever[face={rng.choice(["floor", "wall", "ceiling"])},facing={rng.choice(FOUR)},powered={rng.choice(["true", "false"])}]'),
        (0.01, lambda: 'note_block'),
        (0.01, lambda: 'target'),
        (0.01, lambda: f'dispenser[facing={rng.choice(SIX)}]'),
        (0.01, lambda: f'dropper[facing={rng.choice(SIX)}]'),
        (0.01, lambda: f'hopper[facing={rng.choice(["down"] + FOUR)}]'),
        (0.01, lambda: 'daylight_detector'),
    ]
    acc = 0.0
    for p, make in table:
        acc += p
        if r < acc:
            return make()
    return 'air'


# A machine: `setup` is a list of ('fill', (x1, y1, z1), (x2, y2, z2), state) and ('setblock', (x, y, z), state)
# in the order the commands run; `events` maps a tick to the setblocks sent before that tick's step.

def soup(number, seed, ticks):
    """`soup()` of tools/redstone_diff.py: a random 8 x 3 x 8 cell of components, two clocks of redstone blocks and
    air, from the seed alone."""
    rng = random.Random(seed * 100003 + number)
    sx, sy, sz = 8, 3, 8
    setup = [('fill', (-1, -1, -1), (sx, -1, sz), STONE)]
    for y in range(sy):
        for x in range(sx):
            for z in range(sz):
                state = component(rng)
                if state != 'air':
                    setup.append(('setblock', (x, y, z), state))

    def cell():
        return rng.randrange(sx), rng.randrange(sy), rng.randrange(sz)

    events = {}
    for tick in (0, 3, 8, 14):
        events.setdefault(tick, []).append(('setblock', cell(), 'redstone_block'))
    for tick in (6, 11, 19):
        events.setdefault(tick, []).append(('setblock', cell(), 'air'))
    return {'name': f'soup-s{seed}-{number}', 'family': 'soup', 'setup': setup, 'events': events, 'ticks': ticks}


def fixed(name, ticks):
    """`fixed()` of tools/redstone_diff.py. Setup and events are the same commands, as tuples."""
    slab = name.startswith('slab-')
    if slab:
        name = name[5:]
        setup = [('fill', (-1, -1, -1), (8, -1, 8), STONE)]
    else:
        setup = [('fill', (-1, -1, -1), (15, -1, 8), STONE)]
    events = {}

    def sb(x, y, z, state, items=None):
        setup.append(('setblock', (x, y, z), state, items))

    def at_tick(tick, x, y, z, state, items=None):
        events.setdefault(tick, []).append(('setblock', (x, y, z), state, items))

    if name == 'observer-line':
        for x in range(1, 7):
            sb(x, 0, 2, 'observer[facing=east]')
        at_tick(1, 7, 0, 2, 'stone')
        at_tick(9, 7, 0, 2, 'air')
    elif name == 'piston-slime-train':
        sb(1, 0, 2, 'sticky_piston[facing=east]')
        sb(2, 0, 2, 'slime_block')
        sb(3, 0, 2, 'stone')
        sb(4, 0, 2, 'slime_block')
        sb(2, 1, 2, 'piston[facing=east]')
        sb(0, 0, 2, 'lever[face=floor,facing=east,powered=false]')
        at_tick(2, 0, 0, 2, 'redstone_block')
        at_tick(12, 0, 0, 2, 'air')
    elif name == 'single-piston':
        sb(2, 0, 2, 'piston[facing=east]')
        sb(3, 0, 2, 'stone')
        at_tick(2, 2, 1, 2, 'redstone_block')
        at_tick(10, 2, 1, 2, 'air')
    elif name == 'single-sticky':
        sb(2, 0, 2, 'sticky_piston[facing=east]')
        sb(3, 0, 2, 'stone')
        at_tick(2, 2, 1, 2, 'redstone_block')
        at_tick(10, 2, 1, 2, 'air')
    elif name.startswith('fl-'):
        # train-a on floors of different shapes (z is the row the machine is in: 2)
        rows = {'row': (2, 2), 'three': (1, 3), 'five': (0, 4), 'slab': (-1, 8)}[name[3:]]
        setup = [('fill', (-1, -1, -1), (15, -1, 8), 'minecraft:air'),
                 ('fill', (-1, -1, rows[0]), (8, -1, rows[1]), STONE)]
        sb(1, 0, 2, 'sticky_piston[facing=east]')
        sb(2, 0, 2, 'slime_block')
        at_tick(2, 0, 0, 2, 'redstone_block')
        at_tick(12, 0, 0, 2, 'air')
    elif name.startswith('drag-'):
        # A sticky piston pushes a slime block that drags a row of N stone blocks under it, the row pushing the
        # blocks ahead of it: N + 1 blocks move.
        n = int(name[5:])
        setup = [('fill', (-1, -1, -1), (15, -1, 8), 'minecraft:air'), ('fill', (2, -1, 2), (1 + n, -1, 2), STONE)]
        sb(1, 0, 2, 'sticky_piston[facing=east]')
        sb(2, 0, 2, 'slime_block')
        at_tick(2, 0, 0, 2, 'redstone_block')
        at_tick(12, 0, 0, 2, 'air')
    elif name.startswith('e-'):
        kind = name[2:]
        if kind == 'back-power':
            sb(1, 0, 2, 'sticky_piston[facing=east]')
            sb(2, 0, 2, 'stone')
        elif kind == 'slime-floor':
            sb(1, 0, 2, 'sticky_piston[facing=east]')
            sb(2, 0, 2, 'slime_block')
        elif kind == 'slime-air':
            setup.append(('fill', (0, -1, 0), (8, -1, 4), 'minecraft:air'))
            sb(1, 0, 2, 'sticky_piston[facing=east]')
            sb(2, 0, 2, 'slime_block')
        elif kind == 'slime-air-above':
            setup.append(('fill', (0, -1, 0), (8, -1, 4), 'minecraft:air'))
            sb(1, 0, 2, 'sticky_piston[facing=east]')
            sb(2, 0, 2, 'stone')
            sb(2, 1, 2, 'slime_block')
        at_tick(2, 0, 0, 2, 'redstone_block')
        at_tick(12, 0, 0, 2, 'air')
    elif name.startswith('push-'):
        # A piston pushes a chain of N stone blocks east; 12 is vanilla's limit, 13 blocks it.
        n = int(name[5:])
        sb(0, 0, 2, 'piston[facing=east]')
        for k in range(n):
            sb(1 + k, 0, 2, STONE)
        at_tick(2, 0, 1, 2, 'redstone_block')
        at_tick(10, 0, 1, 2, 'air')
    elif name.startswith('train-'):
        # A sticky piston pushes a line of blocks east; the variants add to the line.
        kind = name[6:]
        sb(1, 0, 2, 'sticky_piston[facing=east]')
        sb(2, 0, 2, 'slime_block')
        if kind in ('b', 'c', 'd'):
            sb(3, 0, 2, STONE)
            sb(4, 0, 2, 'slime_block')
        if kind in ('c', 'd'):
            sb(2, 1, 2, 'piston[facing=east]')
        if kind == 'd':
            sb(5, 0, 2, STONE)
        at_tick(2, 0, 0, 2, 'redstone_block')
        at_tick(12, 0, 0, 2, 'air')
    elif name == 'torch-ring':
        # Three torches on a column of stone, each powering the block the next one is on.
        for x, z in [(2, 2), (4, 2), (3, 4)]:
            sb(x, 0, z, STONE)
        sb(3, 0, 2, 'redstone_wire')
        sb(4, 1, 2, 'redstone_wire')
        sb(2, 1, 2, 'redstone_torch')
        sb(4, 0, 3, 'redstone_wire')
        sb(3, 1, 4, 'redstone_torch')
        at_tick(0, 2, 2, 2, 'redstone_block')
        at_tick(5, 2, 2, 2, 'air')
    elif name == 'repeater-pulse':
        sb(1, 0, 2, 'lever[face=floor,facing=east,powered=false]')
        for x in range(2, 7):
            sb(x, 0, 2, f'repeater[facing=east,delay={1 + x % 4}]')
        sb(7, 0, 2, 'redstone_lamp')
        at_tick(0, 1, 0, 2, 'redstone_block')
        at_tick(1, 1, 0, 2, 'air')
        at_tick(10, 1, 0, 2, 'redstone_block')
    elif name == 'comparator-clock':
        sb(2, 0, 2, 'comparator[facing=east,mode=subtract]')
        sb(3, 0, 2, 'redstone_wire')
        sb(3, 0, 3, 'repeater[facing=west,delay=1]')
        sb(2, 0, 3, 'redstone_wire')
        sb(1, 0, 2, 'redstone_block')
        at_tick(4, 1, 0, 2, 'air')
    elif name == 'observer-piston-bud':
        sb(2, 0, 2, 'observer[facing=east]')
        sb(3, 0, 2, STONE)
        sb(1, 0, 2, 'sticky_piston[facing=west]')
        sb(1, 1, 2, 'redstone_wire')
        at_tick(2, 3, 0, 2, 'dirt')
        at_tick(7, 3, 0, 2, 'air')
    elif name == 'observer-chain':
        # A BUD-style chain of two observers: the stone in front of the second one is removed at tick 1, the
        # second observer pulses its back into the first, and the first lights the lamp at x=0.
        sb(0, 0, 2, 'redstone_lamp')
        sb(1, 0, 2, 'observer[facing=west]')
        sb(2, 0, 2, 'observer[facing=west]')
        sb(3, 0, 2, STONE)
        at_tick(1, 3, 0, 2, 'air')
        at_tick(6, 3, 0, 2, 'stone')
    elif name == 'observer-clock':
        # Two observers facing each other, a lamp behind the second one's back.
        sb(1, 0, 2, 'observer[facing=east]')
        sb(2, 0, 2, 'observer[facing=west]')
        sb(3, 0, 2, 'redstone_lamp')
        at_tick(1, 0, 0, 2, 'stone')
        at_tick(8, 0, 0, 2, 'air')
    elif name == 'comparator-subtract-side':
        # Subtract mode: rear power from a block, side power from a torch on the floor; the lamp is its output.
        sb(1, 0, 2, 'redstone_block')
        sb(2, 0, 2, 'comparator[facing=east,mode=subtract,powered=false]')
        sb(2, 0, 3, 'redstone_torch')
        sb(3, 0, 2, 'redstone_lamp')
        at_tick(4, 1, 0, 2, 'air')
        at_tick(8, 1, 0, 2, 'redstone_block')
        at_tick(12, 2, 0, 3, 'air')
    elif name == 'door-redstone':
        # An oak door (two halves) closes and opens with a redstone block beside its lower half.
        sb(2, 0, 2, 'oak_door[facing=east,half=lower,hinge=left,open=false,powered=false]')
        sb(2, 1, 2, 'oak_door[facing=east,half=upper,hinge=left,open=false,powered=false]')
        sb(2, 0, 1, 'redstone_block')
        at_tick(3, 2, 0, 1, 'air')
        at_tick(7, 2, 0, 1, 'redstone_block')
    elif name == 'trapdoor-redstone':
        sb(2, 0, 2, 'oak_trapdoor[facing=north,half=bottom,open=false,powered=false,waterlogged=false]')
        sb(2, 0, 1, 'redstone_block')
        at_tick(3, 2, 0, 1, 'air')
        at_tick(7, 2, 0, 1, 'redstone_block')
    elif name == 'fence-gate-redstone':
        sb(2, 0, 2, 'oak_fence_gate[facing=east,in_wall=false,open=false,powered=false]')
        sb(2, 0, 1, 'redstone_block')
        at_tick(3, 2, 0, 1, 'air')
        at_tick(7, 2, 0, 1, 'redstone_block')
    elif name == 'note-block-redstone':
        # A note block: each rising edge of its redstone is one block event (the sound is client-side).
        sb(2, 0, 2, 'note_block[instrument=harp,note=0,powered=false]')
        sb(2, 0, 1, 'redstone_block')
        at_tick(3, 2, 0, 1, 'air')
        at_tick(6, 2, 0, 1, 'redstone_block')
    elif name == 'daylight-detector':
        # Fixed time: the detector's power is the sky light of its cell, read by a lamp beside it.
        sb(2, 0, 2, 'daylight_detector[inverted=false,power=0]')
        sb(3, 0, 2, 'redstone_lamp')
        sb(2, 0, 3, 'daylight_detector[inverted=true,power=0]')
        sb(3, 0, 3, 'redstone_lamp')
    elif name == 'target-power':
        # A target powered by its own state (projectile hits are entity-driven and not modelled): the lamp beside it
        # follows the power property, through the neighbour updates of a setblock.
        sb(2, 0, 2, 'target[power=15]')
        sb(3, 0, 2, 'redstone_lamp')
        at_tick(3, 2, 0, 2, 'target[power=0]')
        at_tick(7, 2, 0, 2, 'target[power=15]')
    elif name == 'comparator-chest':
        # A chest behind a comparator in compare mode: its fill level is the signal, and the lamp lights while it is above zero.
        chest = 'chest[facing=north,type=single,waterlogged=false]'
        sb(1, 0, 2, chest, [(0, 'minecraft:stone', 4)])
        sb(2, 0, 2, 'comparator[facing=east,mode=compare,powered=false]')
        sb(3, 0, 2, 'redstone_lamp')
        at_tick(2, 1, 0, 2, chest, [(0, 'minecraft:stone', 64), (1, 'minecraft:stone', 64), (2, 'minecraft:stone', 64)])
        at_tick(5, 1, 0, 2, chest, [(4, 'minecraft:stone', 1)])
        at_tick(8, 1, 0, 2, chest, [])
    elif name == 'comparator-barrel':
        barrel = 'barrel[facing=up,open=false]'
        sb(1, 0, 2, barrel, [(13, 'minecraft:stone', 16)])
        sb(2, 0, 2, 'comparator[facing=east,mode=compare,powered=false]')
        sb(3, 0, 2, 'redstone_lamp')
        at_tick(3, 1, 0, 2, barrel, [(0, 'minecraft:stone', 64), (1, 'minecraft:stone', 64)])
        at_tick(6, 1, 0, 2, barrel, [])
    elif name == 'hopper-lock':
        # A hopper is locked while a neighbour is powered (HopperBlock.checkPoweredState, HopperBlock).
        sb(2, 0, 2, 'hopper[facing=down,enabled=true]')
        at_tick(3, 2, 0, 1, 'redstone_block')
        at_tick(7, 2, 0, 1, 'air')
    elif name == 'dropper-trigger':
        # An empty dropper: a rising redstone edge sets TRIGGERED and schedules the dispense tick (DispenserBlock).
        sb(2, 0, 2, 'dropper[facing=east,triggered=false]')
        at_tick(2, 2, 0, 1, 'redstone_block')
        at_tick(6, 2, 0, 1, 'air')
    else:
        raise ValueError(name)
    return {'name': ('slab-' if slab else '') + name, 'family': ('slab-' if slab else '') + name,
            'setup': setup, 'events': events, 'ticks': ticks}


def build(count, seed, ticks, only):
    """The machines to run: every hand-built circuit, then `count` soups, filtered by `only` (a substring)."""
    machines = [fixed(name, ticks) for name in FIXED]
    machines += [soup(number, seed, ticks) for number in range(count)]
    return [m for m in machines if not only or only in m['name']]


def command_op(step, facts):
    """A `command` op: `/setblock` at step[1] with state step[2]; step[3], when given, is the container's
    `(slot, item, count)` list, loaded into the block entity the way `BlockInput.place` does."""
    op = {'op': 'command', 'pos': list(step[1]), 'state': state_id(facts, step[2])}
    if len(step) > 3 and step[3] is not None:
        op['items'] = [{'slot': slot, 'id': item, 'count': count, 'snbt': '{id:"%s",count:%d}' % (item, count)}
                       for slot, item, count in step[3]]
    return op


def state_id(facts, text):
    """The release state a `setblock` string names: the listed properties, the rest at the block's default."""
    name, _, rest = text.partition('[')
    if not name.startswith('minecraft:'):
        name = 'minecraft:' + name
    want = dict(part.split('=', 1) for part in rest.rstrip(']').split(',')) if rest else {}
    default = facts.states[facts.defaults[name]][4].get('properties', {})
    found = []
    for index in facts.by_block[name]:
        props = facts.states[index][4].get('properties', {})
        if all(props.get(key) == value for key, value in want.items()) and all(
                props.get(key) == default.get(key) for key in default if key not in want):
            found.append(index)
    if len(found) != 1:
        raise SystemExit(f'{text}: {len(found)} release states match')
    return found[0]


def to_case(machine, facts):
    """One `run` case: the fills as the starting cells, every other command and tick as an op."""
    cells = {}
    ops = []
    setup_commands = False
    for step in machine['setup']:
        if step[0] == 'fill':
            if setup_commands:
                raise SystemExit(f'{machine["name"]}: a fill after a setblock; the case would replay it without updates')
            _, lo, hi, state = step
            for x in range(lo[0], hi[0] + 1):
                for y in range(lo[1], hi[1] + 1):
                    for z in range(lo[2], hi[2] + 1):
                        cells[(x, y, z)] = state_id(facts, state)
        else:
            setup_commands = True
            ops.append(command_op(step, facts))
    ops.append({'op': 'snap'})
    for tick in range(machine['ticks']):
        for step in machine['events'].get(tick, []):
            ops.append(command_op(step, facts))
        ops.append({'op': 'full', 'n': 1, 'snap': True})
    # The origin cell is always present: describe_case reads the state at `pos`. Air cells stay in the list; both
    # sides skip them.
    cells.setdefault((0, 0, 0), facts.defaults['minecraft:air'])
    return {'name': machine['name'], 'family': machine['family'], 'seed': zlib.crc32(machine['name'].encode()),
            'time': 0, 'light': [15, 0], 'mode': 'run', 'pos': [0, 0, 0],
            'cells': [[x, y, z, sid] for (x, y, z), sid in sorted(cells.items())], 'ops': ops}


def first_difference(a, b):
    """(index, oracle line, probe line) of the first line the two outputs disagree on."""
    for index, (x, y) in enumerate(zip(a, b)):
        if x != y:
            return index, x, y
    index = min(len(a), len(b))
    return index, a[index] if index < len(a) else '<end>', b[index] if index < len(b) else '<end>'


def tick_before(lines, index):
    for line in reversed(lines[:index]):
        if line.startswith('tick '):
            return line
    return 'tick (setup)'


def classify(facts, a, b):
    """The kind of the first difference: a cell whose state differs (both block names), a line kind that
    one side has and the other lacks, or an order difference."""
    index, x, y = first_difference(a, b)
    kx, ky = x.split(' ', 1)[0], y.split(' ', 1)[0]
    if kx == 'set' and ky == 'set':
        px, py = x.split()[1], y.split()[1]
        if px != py:
            return 'set order: cell order differs'
        bx = facts.states[int(x.split()[2])][0].removeprefix('minecraft:')
        by = facts.states[int(y.split()[2])][0].removeprefix('minecraft:')
        return f'cell state: oracle {bx} / probe {by}'
    if kx == ky:
        return f'{kx} line differs'
    return f'line kind: oracle {kx} / probe {ky}'


def report(facts, cases, sink):
    totals = Counter(case['family'] for case in cases)
    failed = Counter(label for label, _, _, _ in sink)
    print('\nper scenario (pass/total):')
    for family in sorted(totals, key=lambda f: (f != 'soup', f)):
        print(f'  {family:<28} {totals[family] - failed[family]}/{totals[family]}')
    kinds = Counter()
    where = Counter()
    for label, case, a, b in sink:
        kind = classify(facts, a, b)
        kinds[kind] += 1
        where[tick_before(a, first_difference(a, b)[0])] += 1
    print('\nmismatch classes (first differing line of each mismatched case):')
    for kind, count in kinds.most_common():
        print(f'  {count:4d}  {kind}')
    print('\nfirst differing tick (the snapshot before the difference):')
    for tick, count in where.most_common(8):
        print(f'  {count:4d}  {tick}')


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaBlockUpdateOracle', probe='block_update', count=200)
    parser.add_argument('--ticks', type=int, default=40, help='game ticks each machine runs')
    args = parser.parse_args()
    facts = h.load_facts()
    machines = build(args.count, args.seed, args.ticks, args.only)
    if not machines:
        raise SystemExit(f'no machine matches --only {args.only!r}')
    cases = [to_case(machine, facts) for machine in machines]
    sink = []
    differing = h.execute('redstone-timing', cases, args, facts, group=lambda case: case['family'],
                          unit='scenarios', sink=sink)
    report(facts, cases, sink)
    h.finish(differing)


if __name__ == '__main__':
    main()
