#!/usr/bin/env python3
"""Compare vanilla ItemEntity physics and stack merging with beichen's item rules, case by case.

Two groups, both run on the headless ServerLevel of VanillaBlockUpdateOracle (same cells, same seed):

- `tick`: vanilla `ItemEntity.tick` (ItemEntity) for 40 ticks, against the server's item sequence on the
  pure physics (`mc_physics::fluid::entity_current_push` before and after the move, then `step_item_lane` with the vanilla
  lane `tickCount + getId()`), plus the age step and the 6000-tick despawn (`mc_rules::item_entity`). Flat stone floor at
  y=200 over x,z in [-8, 8], random stone cells, and water or lava patches (source, flowing and falling levels) at y 201-203
  next to the item (buoyancy, flow, the post-move current of ItemEntity). Covers gravity 0.04, the resting skip
  branch (`onGround`, horizontal speed^2 <= 1e-5, lane % 4), block friction x 0.98, the ground bounce, collision, the
  `age` start (0, 5999, 6000, -32768), and the removal. The merge scan is covered by the testkit (`item_merge_scan`).
- `merge`: vanilla `ItemEntity.tryToMerge` (ItemEntity) against `mc_rules::item_entity::try_merge`: the
  target choice (a tie makes `other` the target), the 64-capped transfer, the pickup-delay max and the age min.
- `scan`: the merge gate of `ItemEntity.tick` (ItemEntity; the driver supplies `moved`) and
  `mergeWithNeighbours` (ItemEntity) over a level of the subject and its neighbours: the inflate(0.5, 0, 0.5)
  scan box, the `isMergable` filter, the insertion order of `getEntitiesOfClass`, and the end of the scan once the subject
  is emptied.
- `hurt`: `ItemEntity.hurtServer` (ItemEntity) for cactus, explosion, fire, lava, on-fire and generic sources:
  the invulnerable gate, `ItemStack.canBeHurtBy` (nether stars resist explosions, netherite resists fire), and the
  `(int)(health - damage)` cut that removes the stack at 0 or less. The mob-griefing gate needs a mob source and is not
  driven here.

Floats are printed as IEEE bits. Velocities and the merge results must match exactly. Positions are compared to 1e-9:
vanilla integrates the feet and the server integrates the box centre (feet + 0.125), so the two round differently.

Usage: python3 tools/parity/test_item_parity.py [--count N] [--seed S] [--build DIR] [--only tick|merge|scan|hurt]
Exit status 1 on any difference. Files: `<build>/oracle.txt`, `<build>/probe.txt`, `<build>/cases.jsonl`.
"""
import argparse
import json
import random
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import oracle_harness as oracle  # noqa: E402
import pin  # noqa: E402

FLOOR_Y = 200
FLOOR_RANGE = range(-8, 9)
POS_TOL = 1e-9
VEL_TOL = 0.0
PICKUPS = [0, 10, 40, 32767]
AGES = [0, 1, 300, 5999, 6000, -32768]



def block_ids(facts):
    """State ids the cells use: stone, and water/lava by block `level` (0 source, 1-7 flowing, 8+ falling)."""
    ids = {'stone': facts['defaults']['minecraft:stone']}
    for key, name in (('water', 'minecraft:water'), ('lava', 'minecraft:lava')):
        ids[key] = {}
        for index, state in enumerate(facts['states']):
            if state[0] == name:
                ids[key][int(state[4]['properties']['level'])] = index
    return ids


def floor_cells(stone_id):
    return {(x, FLOOR_Y, z): stone_id for x in FLOOR_RANGE for z in FLOOR_RANGE}


def fluid_patch(rng, ids, around_x, around_z):
    """Water or lava cells at y 201-203 within two blocks of the item: a source, flowing levels, or a falling column."""
    kind = rng.choice(['water', 'lava'])
    levels = sorted(level for level in ids[kind] if level <= 8)
    cells = {}
    for _ in range(rng.randint(1, 8)):
        x = int(around_x) + rng.randint(-2, 2)
        z = int(around_z) + rng.randint(-2, 2)
        y = rng.choice([201, 201, 202, 203])
        cells[(x, y, z)] = ids[kind][rng.choice(levels)]
    return cells


def tick_case(rng, ids):
    resting = rng.random() < 0.4
    x = rng.uniform(-6, 6)
    z = rng.uniform(-6, 6)
    on_floor = rng.random() < 0.6
    feet_y = 201.0 if on_floor else 201.0 + rng.uniform(0.0, 4.0)
    if resting and on_floor:
        vel = [1.0e-4 if rng.random() < 0.5 else 0.0, 0.0, 0.0]
    else:
        vel = [rng.uniform(-0.3, 0.3), rng.uniform(-0.2, 0.2), rng.uniform(-0.3, 0.3)]
    cells = floor_cells(ids['stone'])
    for _ in range(rng.randint(0, 3)):
        sx, sz = rng.randint(-6, 6), rng.randint(-6, 6)
        # A box overlapping stone takes vanilla's random `moveTowardsClosestSpace` push-out (ItemEntity),
        # which the probe does not draw, so the stone stays out of the item's own cells.
        if abs(sx - int(x // 1)) > 1 or abs(sz - int(z // 1)) > 1:
            cells[(sx, 201, sz)] = ids['stone']
    if rng.random() < 0.6:
        cells.update(fluid_patch(rng, ids, x, z))
    return {
        'op': 'tick',
        'id': rng.randint(0, 5000),
        'tick0': rng.randint(0, 5000),
        'pos': [round(x, 6), feet_y, round(z, 6)],
        'vel': vel,
        'on_ground': on_floor,
        'ticks': 40,
        'item': rng.choice(['stone', 'stone', 'stone', 'netherite']),
        'age': rng.choice(AGES),
        'pickup': rng.choice(PICKUPS),
        'seed': 0,
        'cells': [[cx, cy, cz, state] for (cx, cy, cz), state in sorted(cells.items())],
    }


def stack_view(rng):
    egg = rng.random() < 0.2
    max_stack = 16 if egg else 64
    return {
        'item': 'egg' if egg else 'stone',
        'count': rng.randint(1, max_stack),
        'pickup': rng.choice(PICKUPS),
        'age': rng.choice(AGES),
        'target': rng.randint(0, 1),
    }


def merge_case(rng, ids):
    return {
        'op': 'merge',
        'a': stack_view(rng),
        'b': stack_view(rng),
        'seed': 0,
        'cells': [[cx, cy, cz, state] for (cx, cy, cz), state in sorted(floor_cells(ids['stone']).items())],
    }


def scan_case(rng, ids):
    def placed(view, x, z, feet_y):
        return dict(view, pos=[round(x, 6), feet_y, round(z, 6)])

    sx, sz = rng.uniform(-3, 3), rng.uniform(-3, 3)
    subject = placed(stack_view(rng), sx, sz, FLOOR_Y + 1.0)
    others = []
    for _ in range(rng.randint(0, 5)):
        feet_y = FLOOR_Y + 1.0 if rng.random() < 0.7 else FLOOR_Y + 1.0 + rng.uniform(0.0, 0.5)
        others.append(placed(stack_view(rng), sx + rng.uniform(-1.6, 1.6), sz + rng.uniform(-1.6, 1.6), feet_y))
    return {
        'op': 'scan',
        'tick': rng.randint(0, 80),
        'moved': rng.random() < 0.5,
        'subject': subject,
        'others': others,
        'seed': 0,
        'cells': [[cx, cy, cz, state] for (cx, cy, cz), state in sorted(floor_cells(ids['stone']).items())],
    }


def hurt_case(rng, ids):
    return {
        'op': 'hurt',
        'item': rng.choice(['stone', 'egg', 'netherite', 'nether_star']),
        'count': rng.randint(1, 4),
        'pickup': rng.choice(PICKUPS),
        'age': rng.choice(AGES),
        'target': rng.randint(0, 1),
        'source': rng.choice(['cactus', 'explosion', 'in_fire', 'lava', 'on_fire', 'generic']),
        'invulnerable': rng.random() < 0.15,
        'health': rng.randint(1, 5),
        'damage': rng.choice([0.5, 1.0, 1.5, 2.0, 4.0]),
        'seed': 0,
        'cells': [[cx, cy, cz, state] for (cx, cy, cz), state in sorted(floor_cells(ids['stone']).items())],
    }


def cases(count, seed, only, ids):
    rng = random.Random(seed)
    out = []
    for _ in range(count):
        kind = only or rng.choice(['tick', 'merge', 'scan', 'hurt'])
        out.append({'tick': tick_case, 'merge': merge_case, 'scan': scan_case, 'hurt': hurt_case}[kind](rng, ids))
    return out


def decode(hex_text):
    return struct.unpack('>d', bytes.fromhex(hex_text))[0]


def compare_case(oracle_lines, probe_lines):
    """Returns None when the two cases agree, else a short reason."""
    if len(oracle_lines) != len(probe_lines):
        return f'{len(oracle_lines)} oracle lines, {len(probe_lines)} probe lines'
    for left, right in zip(oracle_lines, probe_lines):
        a, b = left.split(), right.split()
        if a[:1] == ['tick'] and b[:1] == ['tick']:
            if a[1] != b[1]:
                return f'tick index {a[1]} vs {b[1]}'
            for i in (2, 3, 4):
                if abs(decode(a[i]) - decode(b[i])) > POS_TOL:
                    return f'tick {a[1]} position {"xyz"[i - 2]}: oracle {decode(a[i])!r} probe {decode(b[i])!r}'
            for i in (5, 6, 7):
                if abs(decode(a[i]) - decode(b[i])) > VEL_TOL:
                    return f'tick {a[1]} velocity {"xyz"[i - 5]}: oracle {decode(a[i])!r} probe {decode(b[i])!r}'
            if a[8] != b[8]:
                return f'tick {a[1]} onGround: oracle {a[8]} probe {b[8]}'
            if a[9:] != b[9:]:
                return f'tick {a[1]} age/removed: oracle {a[9:]} probe {b[9:]}'
        elif a != b:
            return f'oracle {left!r} probe {right!r}'
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=200, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--only', choices=['tick', 'merge', 'scan', 'hurt'], help='one group')
    parser.add_argument('--build', help='work directory (default: .local/parity/item-parity)')
    args = parser.parse_args()

    release = pin.target()
    oracle.fixtures(release)
    facts = json.loads((Path(oracle.resources(release)) / 'facts.json').read_text(encoding='utf-8'))
    ids = block_ids(facts)
    generated = cases(args.count, args.seed, args.only, ids)

    build = Path(args.build) if args.build else oracle.CACHE / 'item-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')

    oracle.compile_oracle(release, ['VanillaBlockUpdateOracle', 'VanillaItemOracle', 'ParityData'])
    binary = oracle.build_probe()
    oracle.probe_run(binary, ['item', oracle.resources(release), cases_path, build / 'probe.txt'], build, 'probe')
    oracle.java_run(release, 'VanillaItemOracle', [oracle.resources(release), cases_path, build / 'oracle.txt'], build, 'oracle')

    left = oracle.split_cases((build / 'oracle.txt').read_text(encoding='utf-8', errors='replace'))
    right = oracle.split_cases((build / 'probe.txt').read_text(encoding='utf-8', errors='replace'))
    if len(left) != len(generated) or len(right) != len(generated):
        raise SystemExit(f'{len(left)} oracle / {len(right)} probe cases for {len(generated)} inputs')

    totals = {}
    failures = []
    for index, (case, a, b) in enumerate(zip(generated, left, right)):
        group = case['op']
        totals.setdefault(group, [0, 0])
        totals[group][1] += 1
        if a and a[0].startswith('oracle error'):
            failures.append((index, group, 'oracle error ' + a[0]))
            continue
        reason = compare_case(a, b)
        if reason is None:
            totals[group][0] += 1
        else:
            failures.append((index, group, reason))

    print(f'{release}: VanillaItemOracle / parity-probe item')
    for group in sorted(totals):
        ok, n = totals[group]
        print(f'  {group}: {ok}/{n}')
    passed = sum(v[0] for v in totals.values())
    total = sum(v[1] for v in totals.values())
    print(f'{passed}/{total} cases match ({total - passed} differences)')
    for index, group, reason in failures[:25]:
        print(f'  case {index} [{group}]: {reason}')
    raise SystemExit(1 if failures else 0)


if __name__ == '__main__':
    main()
