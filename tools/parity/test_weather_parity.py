#!/usr/bin/env python3
"""Compare vanilla's weather ticks with beichen-world's, per family.

    tools/parity/test_weather_parity.py --count 200 --seed 7 [--family advance|precip|all]

`advance` (vanilla `ServerLevel.advanceWeatherCycle` and the level easing): each case is one saved WeatherData state
(timers, flags, eased levels) and the level random's seed. The oracle (`VanillaWeatherOracle`) runs
`advanceWeatherCycle` on the headless level of `VanillaBlockUpdateOracle` for `ticks` ticks; the probe
(`parity-probe weather`) runs `beichen_world::weather::advance` and `ease` on the same seed. Every tick prints the
saved fields, the two levels as float bits and the next long of the level random.

`precip` (vanilla `ServerLevel.tickPrecipitation`, ServerLevel): each case is a small column setup
(surface kinds of a 16x16 chunk: ground, water, cauldrons, snow layers, ice, a roof), one biome for every loaded
chunk, `max_snow_accumulation_height`, the raining flag and a list of columns. Each call prints the level random's next
long (the cauldron rolls draw from it) and the states of a fixed Y window in that column.

`strikes` (vanilla `ServerLevel.tickThunder`, ServerLevel, with the 1-in-100000 roll forced): each case is
one chunk of a flat stone floor with roofs, rods (some buried), copper, water, stone tops and zombies, under a raining
storm. Each call strikes the chunk; the oracle (`VanillaWeatherOracle.runStrikes`) and the probe (`parity-probe weather`,
`run_strike_case`) print the strike cell, the level random's next long, the watched cells and every zombie's health.

Exit status is 1 when any case of any requested family differs.
"""
import argparse
import json
import random
import struct
from pathlib import Path

try:
    from . import oracle_harness as oracle, pin
except ImportError:
    import oracle_harness as oracle
    import pin

TICKS = 400
PRECIP_CALLS = (6, 24)
WINDOW = (57, 68)
BIOMES = [
    'minecraft:plains', 'minecraft:snowy_plains', 'minecraft:desert', 'minecraft:taiga',
    'minecraft:frozen_peaks', 'minecraft:jagged_peaks', 'minecraft:frozen_ocean', 'minecraft:ocean',
    'minecraft:cold_ocean', 'minecraft:lush_caves', 'minecraft:snowy_taiga', 'minecraft:stony_peaks',
]


def f32(value):
    """The float32 nearest `value`, so the JSON number is exactly the level the oracle reads."""
    return struct.unpack('<f', struct.pack('<f', value))[0]


def timer(rng, long_max):
    """Mostly short timers, so the flips land inside the ticks; sometimes a long one."""
    return rng.randrange(0, 40) if rng.random() < 0.6 else rng.randrange(0, long_max)


def advance_cases(count, seed):
    rng = random.Random(seed)
    for _ in range(count):
        yield {
            'seed': rng.randrange(1 << 40),
            'ticks': TICKS,
            'clear': rng.randrange(0, 60) if rng.random() < 0.2 else 0,
            'rain': timer(rng, 200000),
            'thunder': timer(rng, 200000),
            'raining': rng.random() < 0.4,
            'thundering': rng.random() < 0.3,
            'rainLevel': f32(rng.random()),
            'thunderLevel': f32(rng.random()),
        }


class States:
    """Release state ids by their `Block{...}[...]` description (facts.json `states`, index = release id)."""

    def __init__(self, facts):
        self.ids = {row[3]: index for index, row in enumerate(facts['states'])}

    def __call__(self, description):
        return self.ids[description]


def precip_column(rng, states, cells, x0, z0):
    """One column's surface at ground level 60 (stone below), with the kinds the surface arms act on."""
    x, z = x0, z0
    kind = rng.choice(['ground', 'ground', 'water', 'flowing', 'cauldron', 'water_cauldron', 'powder_cauldron',
                       'lava_cauldron', 'snow', 'ice', 'roof', 'air'])
    cells.append([x, 59, z, states('Block{minecraft:stone}')])
    if kind == 'ground':
        cells.append([x, 60, z, states('Block{minecraft:dirt}')])
    elif kind == 'water':
        cells.append([x, 60, z, states('Block{minecraft:water}[level=0]')])
    elif kind == 'flowing':
        cells.append([x, 60, z, states('Block{minecraft:water}[level=%d]' % rng.randint(1, 7))])
    elif kind == 'cauldron':
        cells.append([x, 60, z, states('Block{minecraft:cauldron}')])
    elif kind == 'water_cauldron':
        cells.append([x, 60, z, states('Block{minecraft:water_cauldron}[level=%d]' % rng.randint(1, 3))])
    elif kind == 'powder_cauldron':
        cells.append([x, 60, z, states('Block{minecraft:powder_snow_cauldron}[level=%d]' % rng.randint(1, 3))])
    elif kind == 'lava_cauldron':
        cells.append([x, 60, z, states('Block{minecraft:lava_cauldron}')])
    elif kind == 'snow':
        cells.append([x, 60, z, states('Block{minecraft:dirt}')])
        cells.append([x, 61, z, states('Block{minecraft:snow}[layers=%d]' % rng.randint(1, 8))])
    elif kind == 'ice':
        cells.append([x, 60, z, states('Block{minecraft:ice}')])
    elif kind == 'roof':
        cells.append([x, 60, z, states('Block{minecraft:dirt}')])
        cells.append([x, 70, z, states('Block{minecraft:stone}')])
    # 'air': the bare stone column's ground at 60 is air (the surface is the stone at 59).


def precip_cases(count, seed, states):
    rng = random.Random(seed)
    for _ in range(count):
        cells = []
        for x in range(16):
            for z in range(16):
                precip_column(rng, states, cells, x, z)
        calls = [[rng.randrange(0, 16), rng.randrange(0, 16)] for _ in range(rng.randint(*PRECIP_CALLS))]
        case = {
            'seed': rng.randrange(1 << 40),
            'time': 0,
            'cells': cells,
            'raining': rng.random() < 0.8,
            'biome': rng.choice(BIOMES),
            'calls': calls,
            'window': list(WINDOW),
        }
        if rng.random() < 0.3:
            case['gamerules'] = {'max_snow_accumulation_height': rng.choice([0, 1, 3, 8])}
        yield case


STRIKE_CHUNK = (0, 0)
STRIKE_PLAIN = ['open'] * 6 + ['stone_top'] * 2 + ['copper'] * 3 + ['water'] * 2 + ['roof'] * 2
STRIKE_RODS = ['rod', 'buried_rod']
STRIKE_MOBS = {'open', 'stone_top', 'copper', 'water', 'roof'}
STRIKE_COPPER = ['minecraft:copper_block', 'minecraft:exposed_copper', 'minecraft:weathered_copper',
                 'minecraft:oxidized_copper', 'minecraft:waxed_oxidized_copper']


def strike_cases(count, seed, facts):
    """One chunk per case. The floor is stone at 59 everywhere; `before` blocks go in before the settle ticks, `after`
    blocks once they ran (the oracle has no ticks, so the floor and both lists are plain cells for it)."""
    rng = random.Random(seed)
    defaults = facts['defaults']
    x0, z0 = STRIKE_CHUNK[0] * 16, STRIKE_CHUNK[1] * 16
    for _ in range(count):
        kinds = STRIKE_PLAIN + (STRIKE_RODS if rng.random() < 0.5 else [])
        floor, before, after, mobs, watch = [], [], [], [], []
        for dx in range(16):
            for dz in range(16):
                x, z = x0 + dx, z0 + dz
                kind = rng.choice(kinds)
                floor.append([x, 59, z, 'minecraft:stone'])
                if kind == 'roof':
                    before.append([x, 66, z, 'minecraft:stone'])
                elif kind == 'buried_rod':
                    before.append([x, 61, z, 'minecraft:stone'])
                    after.append([x, 60, z, 'minecraft:lightning_rod'])
                elif kind == 'rod':
                    after.append([x, 60, z, 'minecraft:lightning_rod'])
                elif kind == 'copper':
                    after.append([x, 60, z, rng.choice(STRIKE_COPPER)])
                elif kind == 'water':
                    after.append([x, 60, z, 'minecraft:water'])
                elif kind == 'stone_top':
                    after.append([x, 60, z, 'minecraft:stone'])
                if kind in STRIKE_MOBS and rng.random() < 0.1:
                    mobs.append([x + 0.5, 61.0, z + 0.5])
                if kind != 'open':
                    watch.extend([x, y, z] for y in range(59, 62))
        cells = [[x, y, z, defaults[name]] for x, y, z, name in floor + before + after]
        yield {
            'seed': rng.randrange(1 << 40),
            'rand': rng.randrange(-(1 << 31), 1 << 31),
            'raining': rng.random() < 0.9,
            'biome': 'minecraft:plains',
            'cells': cells,
            'before': before,
            'after': after,
            'mobs': mobs,
            'watch': watch,
            'calls': [list(STRIKE_CHUNK) for _ in range(rng.randint(1, 3))],
            'strikes': True,
        }


def first_difference(a, b):
    for index in range(min(len(a), len(b))):
        if a[index] != b[index]:
            return index, a[index], b[index]
    return min(len(a), len(b)), f'<{len(a)} lines>', f'<{len(b)} lines>'


def run_family(family, count, seed, build, id, cases_path, cases_text):
    """Write the cases, run both sides, compare case by case. Returns (matched, total, mismatches, inputs)."""
    build.mkdir(parents=True, exist_ok=True)
    cases_path.write_text(cases_text)
    binary = oracle.build_probe()
    oracle.probe_run(binary, ['weather', oracle.resources(id), cases_path, build / 'probe.txt'], build, 'probe')
    oracle.java_run(id, 'VanillaWeatherOracle', [oracle.resources(id), cases_path, build / 'oracle.txt'],
                    build, 'oracle')
    left = oracle.split_cases((build / 'oracle.txt').read_text(encoding='utf-8', errors='replace'))
    right = oracle.split_cases((build / 'probe.txt').read_text(encoding='utf-8', errors='replace'))
    if len(left) != len(right):
        raise SystemExit(f'{len(left)} oracle cases, {len(right)} probe cases in {build}')
    case_inputs = cases_path.read_text().splitlines()
    mismatches = []
    for index, (a, b) in enumerate(zip(left, right)):
        if a and a[0].startswith('error'):
            mismatches.append((index, 'oracle', a[0], None, None))
        elif a != b:
            line, ours, theirs = first_difference(a, b)
            mismatches.append((index, 'diff', line, ours, theirs))
    matched = len(left) - len(mismatches)
    print(f'seed {seed} [{family}]: {matched}/{len(left)} cases match, {len(mismatches)} mismatches')
    for index, kind, line, ours, theirs in mismatches[:5]:
        print(f'  case {index}: {case_inputs[index][:240]}')
        if kind == 'oracle':
            print(f'    oracle error: {line}')
        else:
            print(f'    first difference at line {line}: oracle {ours!r} probe {theirs!r}')
    (build / 'differences.json').write_text(json.dumps({
        'release': id, 'harness': 'weather', 'family': family, 'seed': seed, 'cases': len(left),
        'matched': matched, 'mismatches': len(mismatches),
        'first': [[index, kind, str(line), ours, theirs] for index, kind, line, ours, theirs in mismatches[:5]],
    }, indent=1))
    return matched, len(left), mismatches


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=200, help='cases to generate per family')
    parser.add_argument('--seed', type=int, default=7)
    parser.add_argument('--family', choices=['advance', 'precip', 'strikes', 'all'], default='all')
    parser.add_argument('--build', help='work directory (default: .local/parity/weather/seed-<n>)')
    args = parser.parse_args()
    build = Path(args.build) if args.build else oracle.CACHE / 'weather' / f'seed-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    id = pin.target()
    oracle.compile_oracle(id, ['VanillaWeatherOracle', 'VanillaBlockUpdateOracle', 'ParityData'])
    oracle.fixtures(id)
    facts = json.loads((oracle.resources(id) / 'facts.json').read_text(encoding='utf-8'))
    families = ['advance', 'precip', 'strikes'] if args.family == 'all' else [args.family]
    print(f'{pin.describe()} — VanillaWeatherOracle / parity-probe weather')
    failed = False
    for family in families:
        if family == 'advance':
            cases_text = ''.join(json.dumps(case) + '\n' for case in advance_cases(args.count, args.seed))
        elif family == 'precip':
            cases_text = ''.join(json.dumps(case) + '\n'
                                 for case in precip_cases(args.count, args.seed, States(facts)))
        else:
            cases_text = ''.join(json.dumps(case) + '\n' for case in strike_cases(args.count, args.seed, facts))
        _, _, mismatches = run_family(family, args.count, args.seed, build / family,
                                      id, build / family / 'cases.jsonl', cases_text)
        failed = failed or bool(mismatches)
    raise SystemExit(1 if failed else 0)


if __name__ == '__main__':
    main()
