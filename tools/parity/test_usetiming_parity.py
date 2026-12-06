#!/usr/bin/env python3
"""Compare vanilla item-use timing with beichen's, case by case, on the real server (no fakes on our side).

Two groups:

- `use`: `LivingEntity.startUsingItem` and `updatingUsingItem` (LivingEntity) for
  a held item, one tick at a time for 80 ticks. The oracle calls `updatingUsingItem` once per tick, the same call
  `aiStep` makes; the server runs the same tick through a test client's use packet. Per tick it compares the use
  state (`isUsingItem`, `getUseItemRemainingTicks`), the held stack (count, item, so the consumed stack and the
  glass bottle or bowl remainder show), the food level and saturation, and the active effects (id and amplifier).
  Covers golden apples (absorption, regeneration, resistance), potions (drink and glass bottle), honey, milk bucket
  (remainder), dried kelp, stew, cooked beef, the shield and bow holds (72000), the spyglass (1200), honey and the
  enchanted golden apple (absorption, resistance, regeneration). The ender pearl is in the cooldown group only: its use
  spawns a projectile the headless level cannot host.
- `cooldown`: `UseCooldown.apply` then `ItemCooldowns.tick` for 60 ticks (`UseCooldown`,
  `ItemCooldowns`). Per tick: the group's percent (IEEE bits) and the `ClientboundCooldownPacket`s the
  client received since the last line. The add is flushed with tick 1's frames; an expired group sends
  `group 0` (`ServerItemCooldowns.onCooldownEnded`).

Not compared: sounds and particles (not observable through the oracle's headless level), effect durations (they
decay with the player tick), and the chorus fruit teleport (needs a destination level).

Usage: python3 tools/parity/test_usetiming_parity.py [--count N] [--seed S] [--build DIR] [--only use|cooldown]
Exit status 1 on any difference. Files: `<build>/oracle.txt`, `<build>/probe.txt`, `<build>/cases.jsonl`.
"""
import argparse
import json
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import oracle_harness as oracle  # noqa: E402
import pin  # noqa: E402

# Item -> (max stack, use ticks the oracle should reproduce; informational only).
USE_ITEMS = {
    'golden_apple': 64,
    'enchanted_golden_apple': 64,
    'apple': 64,
    'cooked_beef': 64,
    'dried_kelp': 64,
    'potion': 1,
    'honey_bottle': 16,
    'milk_bucket': 1,
    'suspicious_stew': 1,
    'shield': 1,
    'bow': 1,
    'crossbow': 1,
    'spyglass': 1,
}
COOLDOWN_ITEMS = ['ender_pearl', 'chorus_fruit', 'wind_charge', 'shield', 'golden_apple', 'bow', 'spyglass', 'potion', 'milk_bucket']
DISABLE_AXES = ['wooden_axe', 'iron_axe', 'diamond_axe', 'netherite_axe']
INTERRUPTS = ['slot_same', 'slot_other', 'swap', 'replace']
USE_TICKS = 80
COOLDOWN_TICKS = 60
DISABLE_TICKS = 60


def use_case(rng):
    item = rng.choice(sorted(USE_ITEMS))
    case = {
        'op': 'use',
        'item': item,
        'count': rng.randint(1, USE_ITEMS[item]),
        'food': rng.randint(0, 19),
        'ticks': USE_TICKS,
        'release': 0,
        'interrupt': '',
        'interrupt_tick': 0,
        'slot_item': 'stone',
    }
    if item == 'bow' and rng.random() < 0.7:
        # From tick 2: the probe's use packet starts the use in tick 1's frame, so tick 1 has no pre-release state to read.
        case['release'] = rng.randint(2, USE_TICKS)
    if rng.random() < 0.35:
        kind = rng.choice(INTERRUPTS)
        tick = rng.randint(2, USE_TICKS // 2)
        if tick != case['release']:
            case['interrupt'] = kind
            case['interrupt_tick'] = tick
            if kind.startswith('slot_'):
                case['slot_item'] = item if kind == 'slot_same' else 'stone'
    return case


def cooldown_case(rng):
    return {'op': 'cooldown', 'item': rng.choice(COOLDOWN_ITEMS), 'ticks': COOLDOWN_TICKS}


def disable_case(rng):
    # The shield blocks from the 5th use tick on (BlocksAttacks.blockDelaySeconds 0.25), so the raise is at least 5 ticks.
    return {'op': 'disable', 'axe': rng.choice(DISABLE_AXES), 'raise': rng.randint(5, 20), 'ticks': DISABLE_TICKS}


def cases(count, seed, only):
    rng = random.Random(seed)
    out = []
    for _ in range(count):
        kind = only or rng.choice(['use', 'cooldown', 'disable'])
        if kind == 'use':
            out.append(use_case(rng))
        elif kind == 'cooldown':
            out.append(cooldown_case(rng))
        else:
            out.append(disable_case(rng))
    return out


def compare_case(oracle_lines, probe_lines):
    """Returns None when the two cases agree, else a short reason naming the first differing line."""
    if len(oracle_lines) != len(probe_lines):
        return f'{len(oracle_lines)} oracle lines, {len(probe_lines)} probe lines'
    for left, right in zip(oracle_lines, probe_lines):
        if left != right:
            return f'oracle {left!r}\n      probe  {right!r}'
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=60, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--only', choices=['use', 'cooldown', 'disable'], help='one group')
    parser.add_argument('--build', help='work directory (default: .local/parity/usetiming-parity)')
    args = parser.parse_args()

    release = pin.target()
    oracle.fixtures(release)
    generated = cases(args.count, args.seed, args.only)

    build = Path(args.build) if args.build else oracle.CACHE / 'usetiming-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')

    oracle.compile_oracle(release, ['VanillaUseTimingOracle', 'ParityData'])
    binary = oracle.build_probe()
    oracle.probe_run(binary, ['usetiming', oracle.resources(release), cases_path, build / 'probe.txt'], build, 'probe')
    oracle.java_run(release, 'VanillaUseTimingOracle', [oracle.resources(release), cases_path, build / 'oracle.txt'],
                    build, 'oracle')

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
            failures.append((index, group, case, 'oracle error ' + a[0]))
            continue
        reason = compare_case(a, b)
        if reason is None:
            totals[group][0] += 1
        else:
            failures.append((index, group, case, reason))

    print(f'{release}: VanillaUseTimingOracle / parity-probe usetiming (seed {args.seed})')
    for group in sorted(totals):
        ok, n = totals[group]
        print(f'  {group}: {ok}/{n}')
    passed = sum(v[0] for v in totals.values())
    total = sum(v[1] for v in totals.values())
    print(f'{passed}/{total} cases match ({total - passed} differences)')
    for index, group, case, reason in failures[:25]:
        print(f'  case {index} [{group} {case.get("item")}]: {reason}')
    raise SystemExit(1 if failures else 0)


if __name__ == '__main__':
    main()
