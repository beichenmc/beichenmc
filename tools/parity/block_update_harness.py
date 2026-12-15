#!/usr/bin/env python3
"""Shared driver of the block update differential harness.

derived from horizon-rust/horizon tools/block_update_harness.py at ce5086e, MIT

Cases are JSON lines understood by `VanillaBlockUpdateOracle` (vanilla block code
over a map-backed headless ServerLevel) and `parity-probe block_update` (our
`beichen-world` block code over an offline world). Both print one result block
per case (state changes, pending scheduled ticks, side-effect log, RNG
fingerprint); this module generates the cases, runs both sides through
[`oracle_harness`] and reports differing cases grouped by the block under test.

Differences from Horizon's copy: the case generator reads `facts.json` for the
PINNED release and `pin`/`oracle_harness` replace `lab`/`test_rust_parity`, so
the kit follows `versions/<id>.toml`; `execute` chunks the cases into rounds
(both JVMs start once per round, so a long run does not hold one giant process);
and an `error missing <state>` line on the probe side means the case names a
release block state our tables do not model yet — counted apart from behaviour
diffs, because that is the 26.2 → 26.3 skew of track V, not a port defect.
"""
import argparse
import json
import os
import random
from pathlib import Path

try:
    from . import oracle_harness as oracle, pin
except ImportError:
    import oracle_harness as oracle
    import pin

NEIGHBOUR_PALETTE = [
    'stone', 'dirt', 'grass_block', 'water', 'lava', 'sand', 'oak_log', 'oak_planks', 'farmland', 'snow', 'snow_block',
    'ice', 'packed_ice', 'soul_sand', 'netherrack', 'mycelium', 'podzol', 'gravel', 'glass', 'oak_leaves', 'fire',
    'redstone_block', 'redstone_wire', 'redstone_torch', 'torch', 'lever', 'iron_block', 'magma_block', 'bedrock',
    'cobblestone', 'obsidian', 'tnt', 'oak_slab', 'oak_stairs', 'hopper', 'bamboo', 'cactus', 'sugar_cane', 'kelp',
    'seagrass', 'vine', 'moss_block', 'dripstone_block', 'amethyst_block', 'calcite', 'clay', 'coarse_dirt', 'rooted_dirt',
]

DIRS = [(0, -1, 0), (0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)]


class Facts:
    """The pinned release's block states, read from the oracle's `facts.json`."""

    def __init__(self, resources):
        facts = json.loads((Path(resources) / 'facts.json').read_text())
        self.states = facts['states']
        self.defaults = facts['defaults']
        self.fuel = frozenset(facts['fuel'])
        self.by_block = {}
        for index, state in enumerate(self.states):
            self.by_block.setdefault(state[0], []).append(index)
        self.palette = [name for name in ('minecraft:' + n for n in NEIGHBOUR_PALETTE) if name in self.by_block]
        self.names = list(self.by_block)

    def describe(self, index):
        return self.states[index][3].replace('Block{', '').replace('}', '', 1)

    def neighbour(self, rng, own):
        roll = rng.random()
        if roll < 0.30:
            return rng.choice(self.by_block[rng.choice(self.palette)])
        if roll < 0.45:
            return rng.choice(self.by_block[self.states[own][0]])
        if roll < 0.60:
            return rng.choice(self.by_block[rng.choice(self.names)])
        return None

    def cells(self, rng, origin_state, density=0.55, face_density=0.8, extent=2):
        cells = [[0, 0, 0, origin_state]]
        for x in range(-extent, extent + 1):
            for y in range(-extent, extent + 1):
                for z in range(-extent, extent + 1):
                    if (x, y, z) == (0, 0, 0):
                        continue
                    face = abs(x) + abs(y) + abs(z) == 1
                    if rng.random() > (face_density if face else density):
                        continue
                    state = self.neighbour(rng, origin_state)
                    if state is not None:
                        cells.append([x, y, z, state])
        return cells


def environment(rng):
    case = {'seed': rng.randrange(1 << 40), 'time': rng.randrange(0, 100000)}
    roll = rng.random()
    if roll < 0.5:
        case['light'] = [15, 0]
    elif roll < 0.7:
        case['light'] = [0, 0]
    elif roll < 0.85:
        case['light'] = [rng.randrange(16), rng.randrange(16)]
    else:
        case['light'] = [15, 15]
    if rng.random() < 0.1:
        case['raining'] = True
        case['thundering'] = rng.random() < 0.3
    return case


def put(cells, pos, state):
    for cell in cells:
        if cell[:3] == list(pos):
            cell[3] = state
            return
    cells.append([*pos, state])


def argument_parser(description):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument('--count', type=int, default=4000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--only', help='substring of the block name under test')
    parser.add_argument('--show', type=int, default=1, help='examples printed per block')
    parser.add_argument('--build', help='work directory (default: .local/parity/<harness>)')
    parser.add_argument('--ignore', default='', help='comma separated line prefixes to ignore when comparing (e.g. S,G)')
    parser.add_argument('--chunk', type=int, default=1000, help='cases per oracle/probe round')
    parser.add_argument('--trace-rng', action='store_true',
                        help='also write and verify the per-stream RNG draw traces (round-*/{oracle,probe}-rng.trace)')
    return parser


def load_facts():
    return Facts(oracle.fixtures(pin.target()))


def state_pool(facts, only):
    return [i for i, s in enumerate(facts.states) if not only or only in s[0]]


def _filtered(lines, ignore):
    return [line for line in lines if not line.startswith(ignore)] if ignore else lines


def execute(name, cases, args, facts, group=None, unit='blocks', sink=None):
    """Run `cases` on both sides; print a report and return the number of differing cases.

    `group(case)` names the report line of a case (default: the block it is built around); `sink`, a list, collects
    `(label, case, oracle lines, probe lines)` for every mismatch."""
    label = group or (lambda case: origin_name(case, facts))
    build = Path(args.build) if args.build else oracle.CACHE / name
    build.mkdir(parents=True, exist_ok=True)
    cases = list(cases)
    ignore = tuple(prefix + ' ' for prefix in args.ignore.split(',') if prefix)
    groups, missing, oracle_errors = {}, {}, {}
    trace_divergences = []
    matched = 0
    for start in range(0, len(cases), args.chunk):
        round_cases = cases[start:start + args.chunk]
        round_dir = build / f'round-{start // args.chunk}'
        round_dir.mkdir(parents=True, exist_ok=True)
        cases_path = round_dir / 'cases.jsonl'
        cases_path.write_text(''.join(json.dumps(case) + '\n' for case in round_cases))
        trace = getattr(args, 'trace_rng', False)
        try:
            oracle.differential(name, args.oracle, args.probe, round_dir, cases_path, trace=trace)
        except AssertionError:
            pass  # per-case diff below; a trace divergence is reported after it
        if trace:
            try:
                oracle.verify_draw_traces(round_dir / 'oracle-rng.trace', round_dir / 'probe-rng.trace')
            except (AssertionError, OSError) as error:
                trace_divergences.append(f'{round_dir}: {error}')
        left = oracle.split_cases((round_dir / 'oracle.txt').read_text(encoding='utf-8', errors='replace'))
        right = oracle.split_cases((round_dir / 'probe.txt').read_text(encoding='utf-8', errors='replace'))
        if len(left) != len(round_cases) or len(right) != len(round_cases):
            raise SystemExit(f'{len(round_cases)} inputs, {len(left)} oracle cases, {len(right)} probe cases in {round_dir}')
        for case, a, b in zip(round_cases, left, right):
            if a and a[0].startswith('error'):
                oracle_errors.setdefault(a[0], []).append(case)
                continue
            if b and b[0].startswith('error missing '):
                missing.setdefault(b[0], []).append(case)
                continue
            a, b = _filtered(a, ignore), _filtered(b, ignore)
            if a != b:
                if sink is not None:
                    sink.append((label(case), case, a, b))
                groups.setdefault(label(case), []).append((case, a, b))
            else:
                matched += 1
    total = sum(len(v) for v in groups.values())
    print(f'{pin.describe()} — {args.oracle} / parity-probe {args.probe}')
    for kind, entries in sorted(oracle_errors.items(), key=lambda entry: -len(entry[1])):
        print(f'oracle error x{len(entries)}: {kind} (e.g. {facts.describe(entries[0]["cells"][0][3])})')
    for kind, entries in sorted(missing.items(), key=lambda entry: -len(entry[1])):
        print(f'probe error x{len(entries)}: {kind} (e.g. {facts.describe(entries[0]["cells"][0][3])})')
    print(f'\n{unit} tested: {len({label(case) for case in cases})}')
    for block, entries in sorted(groups.items(), key=lambda entry: -len(entry[1])):
        print(f'{block}: {len(entries)} differing')
        for case, a, b in entries[:args.show]:
            print('  case ' + describe_case(case, facts))
            print('   oracle ' + ' | '.join(a))
            print('   probe  ' + ' | '.join(b))
    for divergence in trace_divergences:
        print(f'rng trace: {divergence}')
    skipped = sum(len(v) for v in oracle_errors.values()) + sum(len(v) for v in missing.values())
    compared = len(cases) - skipped
    print(f'\n{matched}/{compared} compared cases match'
          f' ({total} behaviour mismatches, {skipped} skipped: '
          f'{sum(len(v) for v in oracle_errors.values())} oracle errors, '
          f'{sum(len(v) for v in missing.values())} states our tables lack)')
    (build / 'differences.json').write_text(json.dumps({
        'release': pin.target(), 'harness': name, 'cases': len(cases), 'matched': matched,
        'compared': compared, 'mismatches': total,
        'oracle_errors': sum(len(v) for v in oracle_errors.values()),
        'missing_states': sum(len(v) for v in missing.values()),
        'blocks': {block: [[case, a, b] for case, a, b in entries[:int(os.environ.get('BLOCK_DIFF_CAP', '5'))]] for block, entries in groups.items()},
        'rng_trace_divergences': trace_divergences,
    }))
    # An oracle failure or an unmapped state is unverified, not a match.
    return total + skipped + (1 if trace_divergences and not total else 0)


def split_cases(text, ignore):
    return [oracle._filtered(case, ignore) for case in oracle.split_cases(text)]


def origin_name(case, facts):
    pos = case.get('pos', [0, 0, 0])
    for cell in case['cells']:
        if cell[:3] == pos:
            return facts.states[cell[3]][0]
    return 'minecraft:air'


def describe_case(case, facts):
    pos = case.get('pos', [0, 0, 0])
    parts = [case['mode'], facts.describe(next(c[3] for c in case['cells'] if c[:3] == pos))]
    if case['mode'] == 'shape':
        parts.append(f'dir={case["dir"]} neighbor={facts.describe(case["neighbor"])}')
    if case['mode'] == 'neighbor':
        parts.append(f'from={case["from"]}')
    if case['mode'] == 'place':
        parts.append(f'item={case["item"]} face={case["face"]} cursor={case["cursor"]} yaw={case["yaw"]} '
                     f'pitch={case["pitch"]} sneak={case["sneak"]} creative={case["creative"]} '
                     f'count={case["count"]} player={case["player"]}')
    if case.get('light') not in (None, [15, 0]):
        parts.append(f'light={case["light"]}')
    if case.get('raining'):
        parts.append('raining')
    near = []
    for dx, dy, dz in DIRS:
        at = [pos[0] + dx, pos[1] + dy, pos[2] + dz]
        state = next((c[3] for c in case['cells'] if c[:3] == at), None)
        near.append('air' if state is None else facts.describe(state))
    parts.append('faces=' + ';'.join(near))
    return ' '.join(parts) + f' seed={case["seed"]} time={case.get("time")}'


def finish(differing):
    raise SystemExit(1 if differing else 0)
