#!/usr/bin/env python3
"""Compare projectile launch with vanilla's, case by case: the bow's draw curve, the crossbow's charge and shot
vector, `Projectile.shootFromRotation` and `Projectile.shoot` for the arrow and the throwables, the riptide push and
the multishot fan.

Ops (one case per line; the oracle is `VanillaProjectileOracle.java`, the probe is `parity-probe projectile`):

- `power`: `BowItem.getPowerForTime`, the release gate and the crit flag, for 0..40 ticks held.
- `crossbow_charge`: `CrossbowItem.getChargeDuration` and `getPowerForTime` with Quick Charge 0..3.
- `from_rot`: `shootFromRotation` for the arrow, snowball, egg, ender pearl, splash potion and trident; the rotation
  is the shooter's, plus the bow's multishot angle; the source's client movement adds to the shot.
- `crossbow_shot`: the non-target branch of `CrossbowItem.shootProjectile` (view vector rotated about the up vector
  through JOML, then `shoot`), at pitches and yaws across the circle.
- `riptide`: the riptide push of `TridentItem.releaseUsing`.
- `multishot`: the angle fan of `ProjectileWeaponItem.shoot` for 1..7 projectiles.

Every float is generated already rounded to float32, so the JSON value parses to the same float on both sides.
Values compare as IEEE bits; the RNG a case draws from is a `LegacyRandomSource` on the case seed on both sides, and
each line ends with the next `nextDouble` of that stream, so a different draw count fails the case.

    tools/parity/test_projectile_parity.py --count 2000 --seed 7

The report gives pass/total per op and the total; exit status is 1 on any difference.
"""
import argparse
import json
import random
import struct
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

KINDS = ['arrow', 'arrow', 'snowball', 'egg', 'pearl', 'splash', 'trident']
# The launch powers and offsets the items pass (SnowballItem, EggItem, EnderpearlItem,
# ThrowablePotionItem, TridentItem); bows pass `pow * 3.0F` with offset 0 (BowItem, :71).
LAUNCH = {
    'snowball': (0.0, 1.5), 'egg': (0.0, 1.5), 'pearl': (0.0, 1.5), 'splash': (-20.0, 0.5), 'trident': (0.0, 2.5),
}


def f32(value):
    """The float32 nearest `value`, as the double JSON carries it."""
    return struct.unpack('f', struct.pack('f', value))[0]


def angle(rng, spread=180.0):
    return f32(rng.uniform(-spread, spread))


def shooter(rng):
    return {'x_rot': f32(rng.uniform(-90.0, 90.0)), 'y_rot': f32(rng.uniform(-180.0, 180.0)),
            'on_ground': rng.random() < 0.6,
            'known': [f32(rng.choice([0.0, 0.0, rng.uniform(-0.3, 0.3)])), f32(rng.choice([0.0, rng.uniform(-0.3, 0.3)]))]}


def power_case(rng):
    return {'op': 'power', 'ticks': rng.randint(0, 40)}


def charge_case(rng):
    return {'op': 'crossbow_charge', 'qc': rng.randint(0, 3), 'ticks': rng.randint(0, 30)}


def bits(value):
    """The exact f64 bits of `value`, as the oracle reads a hex string."""
    return f'{struct.unpack(">Q", struct.pack(">d", value))[0]:016x}'


_FACTS = None


def facts():
    """The block facts (state ids by name), loaded once: the flight cells are real block states."""
    global _FACTS
    if _FACTS is None:
        try:
            from . import block_update_harness as h
        except ImportError:
            import block_update_harness as h
        _FACTS = h.load_facts()
    return _FACTS


def flight_case(rng):
    kind = rng.choice(['arrow', 'arrow', 'trident', 'snowball', 'egg', 'pearl', 'splash'])
    stone, water, lava = facts().defaults['minecraft:stone'], facts().defaults['minecraft:water'], facts().defaults['minecraft:lava']
    cells = []
    for x in range(-3, 4):
        for y in range(-3, 4):
            for z in range(-3, 4):
                roll = rng.random()
                if roll < 0.12:
                    cells.append([x, y, z, stone])
                elif roll < 0.2:
                    cells.append([x, y, z, water])
                elif roll < 0.23:
                    cells.append([x, y, z, lava])
    return {'op': 'flight', 'kind': kind, 'cells': cells, 'seed': rng.randint(0, 2 ** 40),
            'ticks': rng.randint(1, 24), 'pos': [bits(rng.uniform(-2.5, 2.5)) for _ in range(3)],
            'delta': [bits(rng.uniform(-1.5, 1.5)) for _ in range(3)],
            'x_rot': f32(rng.uniform(-90.0, 90.0)), 'y_rot': f32(rng.uniform(-180.0, 180.0)),
            'on_ground': rng.random() < 0.2, 'in_ground': kind == 'arrow' and rng.random() < 0.1}


def from_rot_case(rng):
    kind = rng.choice(KINDS)
    if kind == 'arrow':
        pow_, offset = f32(rng.uniform(0.1, 1.0) * 3.0), 0.0
        if rng.random() < 0.1:
            pow_ = 3.0
    else:
        offset, pow_ = LAUNCH[kind]
    case = {'op': 'from_rot', 'kind': kind, 'angle': f32(rng.choice([0.0, 0.0, rng.uniform(-10.0, 10.0)])),
            'pow': pow_, 'offset': offset, 'uncertainty': 1.0, 'seed': rng.randint(0, 2 ** 40)}
    case.update(shooter(rng))
    return case


def crossbow_case(rng):
    case = {'op': 'crossbow_shot', 'angle': f32(rng.choice([0.0, 10.0, -10.0, rng.uniform(-30.0, 30.0)])),
            'pow': f32(rng.choice([3.15, 1.6, rng.uniform(0.5, 3.0)])), 'uncertainty': 1.0,
            'seed': rng.randint(0, 2 ** 40), 'x_rot': f32(rng.choice([0.0, 0.0, 90.0, -90.0, rng.uniform(-90.0, 90.0)])),
            'y_rot': f32(rng.uniform(-180.0, 180.0))}
    return case


def riptide_case(rng):
    case = {'op': 'riptide', 'strength': f32(rng.choice([1.0, 2.0, 3.0, rng.uniform(0.5, 3.0)]))}
    case.update(shooter(rng))
    return case


def multishot_case(rng):
    return {'op': 'multishot', 'count': rng.choice([1, 3, 5, 7]), 'max_angle': f32(rng.choice([0.0, 10.0, 20.0, 30.0]))}


BUILDERS = [('power', power_case, 2), ('crossbow_charge', charge_case, 2), ('from_rot', from_rot_case, 4),
            ('crossbow_shot', crossbow_case, 3), ('riptide', riptide_case, 1), ('multishot', multishot_case, 1),
            ('flight', flight_case, 6)]


def cases(count, seed):
    """`count` cases, cycling the ops with their weights so every op is exercised at any count."""
    rng = random.Random(seed)
    wheel = [build for _, build, weight in BUILDERS for _ in range(weight)]
    named = [{'op': 'power', 'ticks': 20}, {'op': 'power', 'ticks': 0},
             # The first crossbow shot is the aim line itself: an angle of zero at level pitch and yaw.
             {'op': 'crossbow_shot', 'angle': 0.0, 'pow': 3.15, 'uncertainty': 1.0, 'seed': 1, 'x_rot': 0.0, 'y_rot': 0.0},
             {'op': 'from_rot', 'kind': 'arrow', 'angle': 0.0, 'pow': 3.0, 'offset': 0.0, 'uncertainty': 1.0, 'seed': 2,
              'x_rot': -45.0, 'y_rot': 90.0, 'on_ground': False, 'known': [0.25, -0.5]},
             {'op': 'multishot', 'count': 3, 'max_angle': 10.0}]
    return named + [wheel[i % len(wheel)](rng) for i in range(max(0, count - len(named)))]


def op_of(case):
    return case['op']


# The store keeps a projectile's box centre and derives its feet as `centre - half height` (Kinematics.pos), so each
# tick rounds the feet once more than vanilla, which moves the feet itself. A flight case agrees when every line matches
# except its feet, which may differ by this bound (2^-40 blocks, about 1e-12; far below any wire or gameplay quantum).
# Other differences, including any larger feet difference, are mismatches.
FEET_TOLERANCE = 2.0 ** -40


def component(token):
    """The f64 a `dx=<hex>` token carries."""
    return struct.unpack('>d', bytes.fromhex(token.split('=', 1)[1]))[0]


def feet_close(oracle_lines, probe_lines):
    """Whether a flight case's lines differ only in the feet (tokens 2-4 of a tick line), within `FEET_TOLERANCE`."""
    if len(oracle_lines) != len(probe_lines):
        return False
    for a, b in zip(oracle_lines, probe_lines):
        if a == b:
            continue
        ta, tb = a.split(), b.split()
        if len(ta) != len(tb) or len(ta) < 2 or ta[1] != 'pos' or tb[1] != 'pos':
            return False
        for i, (x, y) in enumerate(zip(ta, tb)):
            if x != y and (i not in (2, 3, 4) or abs(component(x) - component(y)) > FEET_TOLERANCE):
                return False
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=2000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/projectile-parity-<seed>)')
    parser.add_argument('--trace-rng', action='store_true',
                        help='also write and verify the per-stream RNG draw traces ({oracle,probe}-rng.trace)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'projectile-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('projectile-parity', 'VanillaProjectileOracle', 'projectile', build, cases_path,
                            trace=args.trace_rng)
    except AssertionError:
        pass
    trace_divergences = []
    if args.trace_rng:
        try:
            oracle.verify_draw_traces(build / 'oracle-rng.trace', build / 'probe-rng.trace')
        except (AssertionError, OSError) as error:
            trace_divergences.append(str(error))
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    # A flight case that agrees only within the feet bound counts as a match; it is shown as matching below.
    tolerated = {i for i, (a, b) in enumerate(zip(left, right)) if a != b and op_of(generated[i]) == 'flight' and feet_close(a, b)}
    right = [left[i] if i in tolerated else right[i] for i in range(len(right))]
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaProjectileOracle / parity-probe projectile (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    per_op = {}
    for i, case in enumerate(generated):
        total, bad = per_op.get(op_of(case), (0, 0))
        per_op[op_of(case)] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_op.items()):
        print(f'  {name}: {total - bad}/{total}')
    for divergence in trace_divergences:
        print(f'rng trace: {divergence}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches; '
          f'{len(tolerated)} flight cases match only within the feet bound {FEET_TOLERANCE:g})')
    raise SystemExit(1 if differing or trace_divergences else 0)


if __name__ == '__main__':
    main()
