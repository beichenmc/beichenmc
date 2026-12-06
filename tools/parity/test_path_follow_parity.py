#!/usr/bin/env python3
"""Compare vanilla path following with beichen's navigation, case by case.

Each case is a zombie or a skeleton on the stepped terrain of `test_path_parity.py`, given `moveTo(target, speed)` with a
random yaw. One navigation tick, one move-control tick and one jump-control tick run on both sides (vanilla
`GroundPathNavigation`, `MoveControl`, `JumpControl` in `VanillaFollowOracle.java`; `parity-probe follow`), and the path
node index, the wanted position, the speed, the yaw and the jump flag must match bit for bit.

Single ticks only: the case is one decision, not a walk. Following a path over N ticks needs the mob's movement to match
vanilla's physics, which this harness does not model; the stuck-detection and sun-trimming paths need tick history.
"""
import argparse
import json
import random
from collections import Counter
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
    from .test_path_parity import KINDS, States, make_case, split
except ImportError:
    import oracle_harness as oracle
    import pin
    from test_path_parity import KINDS, States, make_case, split

# kind: MOVEMENT_SPEED of the kind's `createAttributes()` (as the double the attribute holds): Zombie 0.23F and
# Skeleton 0.25F, widened to double.
FOLLOW_KINDS = {'zombie': 0.23000000298023224, 'skeleton': 0.25}


def make_follow_case(rng, states, index):
    case = make_case(rng, states, index)
    kind = rng.choice(list(FOLLOW_KINDS))
    width, height, step, follow, fall, doors, floats = KINDS[kind]
    case.update(
        kind=kind, bbw=width, bbh=height, step=step, follow=follow, fall=fall, doors=doors, float=floats,
        evaluator='walk', speedAttr=FOLLOW_KINDS[kind], speed=rng.choice([0.5, 1.0, 1.3]),
        yRot=rng.uniform(-180.0, 180.0))
    return case


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--count', type=int, default=200)
    parser.add_argument('--seed', type=int, default=7)
    parser.add_argument('--build', default=None)
    parser.add_argument('--show', type=int, default=3)
    args = parser.parse_args()

    release = pin.target()
    build = Path(args.build or (oracle.CACHE / 'path-follow-parity' / f'seed-{args.seed}'))
    build.mkdir(parents=True, exist_ok=True)
    oracle.compile_oracle(release, ['VanillaFollowOracle', 'ParityData'])
    root = oracle.fixtures(release)
    facts = json.loads((root / 'facts.json').read_text())
    states = States(facts)

    rng = random.Random(args.seed)
    cases = [make_follow_case(rng, states, index) for index in range(args.count)]
    cases_path = build / 'cases.jsonl'
    cases_path.write_text('\n'.join(json.dumps(case) for case in cases) + '\n', encoding='utf-8')

    binary = oracle.build_probe()
    oracle.probe_run(binary, ['follow', root, cases_path, build / 'probe.txt'], build, 'probe')
    oracle.java_run(release, 'VanillaFollowOracle', [root, cases_path, build / 'oracle.txt'], build, 'oracle')

    left = split((build / 'oracle.txt').read_text(encoding='utf-8', errors='replace'))
    right = split((build / 'probe.txt').read_text(encoding='utf-8', errors='replace'))
    if len(left) != len(cases) or len(right) != len(cases):
        raise SystemExit(f'{len(left)} oracle cases, {len(right)} probe cases, {len(cases)} generated')

    passed = 0
    by_kind = Counter()
    shown = 0
    for case, a, b in zip(cases, left, right):
        if a == b:
            passed += 1
            by_kind[(case['kind'], 'pass')] += 1
            continue
        by_kind[(case['kind'], 'fail')] += 1
        if shown < args.show:
            shown += 1
            diff = next(((x, y) for x, y in zip(a, b) if x != y), None)
            if diff is None and len(a) != len(b):
                diff = (f'<{len(a)} lines>', f'<{len(b)} lines>')
            print(f"case {case['index']} kind={case['kind']} start={case['start']} target={case['target']} "
                  f"speed={case['speed']}\n  oracle {diff[0]!r}\n  probe  {diff[1]!r}")
    print(f'{release}: seed {args.seed}: {passed}/{len(cases)} cases match '
          f'({len(cases) - passed} differ; {states.fallbacks} property lookups fell back to defaults)')
    for kind in FOLLOW_KINDS:
        ok, bad = by_kind[(kind, 'pass')], by_kind[(kind, 'fail')]
        if ok or bad:
            print(f'  {kind:12s} {ok}/{ok + bad}')
    raise SystemExit(0 if passed == len(cases) else 1)


if __name__ == '__main__':
    main()
