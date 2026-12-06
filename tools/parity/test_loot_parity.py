#!/usr/bin/env python3
# derived from horizon-rust/horizon tools/test_entity_death_loot_parity.py at afa7e36, MIT
# adapted for BeichenMC: the oracle_harness/pin plumbing instead of lab/test_rust_parity,
# JSONL cases, and one corpus covering every loot group (block drops with tools and
# enchantments, entity death loot with looting, container fill, fishing, named tables)
# where Horizon had a test per group.
"""Compare vanilla loot-table evaluation with beichen mc-loot, case by case.

Each case evaluates one loot table on both sides under the same params and the same
seeds: block drops (`Block.getDrops`, tool enchantments — fortune, silk touch, shears —
and the explosion path), entity death loot (`LivingEntity.dropFromLootTable` — killed by
a player or a mob, looting weapons, fire smelting, sheep colours and shearing, cube
sizes, raider captains, mob equipment), container fill (`LootTable.fill`, seeded and
unseeded), fishing (`gameplay/fishing`, luck of the sea, open water) and arbitrary named
tables under their own param sets.

The oracle is `VanillaLootOracle.java`; the probe is `parity-probe loot`. Stacks compare
as `ItemStack.CODEC` SNBT (`ParityData.canon`); `seed` is the loot-table seed
(`RandomSource.create`), otherwise draws come from the table's `random_sequence`
(`RandomSequences.get(key, world_seed)`), identical on both sides.

    python3 tools/parity/test_loot_parity.py --count 400 --seed 7
"""
import argparse
import json
import random
import re
import zipfile
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

TOOLS = [
    {'id': 'minecraft:diamond_pickaxe'},
    {'id': 'minecraft:diamond_pickaxe', 'ench': {'minecraft:fortune': 3}},
    {'id': 'minecraft:diamond_pickaxe', 'ench': {'minecraft:silk_touch': 1}},
    {'id': 'minecraft:iron_pickaxe'},
    {'id': 'minecraft:shears'},
    {'id': 'minecraft:diamond_axe', 'ench': {'minecraft:fortune': 2}},
    {'id': 'minecraft:diamond_shovel', 'ench': {'minecraft:silk_touch': 1}},
    {'id': 'minecraft:wooden_hoe'},
]
WEAPONS = [
    {'id': 'minecraft:iron_sword'},
    {'id': 'minecraft:diamond_sword', 'ench': {'minecraft:looting': 1}},
    {'id': 'minecraft:diamond_sword', 'ench': {'minecraft:looting': 3}},
    {'id': 'minecraft:golden_sword', 'ench': {'minecraft:fire_aspect': 2}},
    {'id': 'minecraft:diamond_axe', 'ench': {'minecraft:looting': 3, 'minecraft:fire_aspect': 1}},
    {'id': 'minecraft:bow', 'ench': {'minecraft:looting': 3, 'minecraft:flame': 1}},
]
DYES = ['white', 'orange', 'magenta', 'light_blue', 'yellow', 'lime', 'pink', 'gray',
        'light_gray', 'cyan', 'purple', 'blue', 'brown', 'green', 'red', 'black']
FROGS = ['temperate', 'warm', 'cold']
KILLERS = ['minecraft:spider', 'minecraft:skeleton', 'minecraft:wolf', 'minecraft:frog']

# Routed groups: each runs under vanilla's own param set for it (`VanillaLootOracle`), not the named-table path.
ROUTED = ('barter', 'archaeology', 'gift', 'vault', 'spawner')
BRUSHES = [{'id': 'minecraft:brush'}]
TRIAL_KEYS = [{'id': 'minecraft:trial_key'}, {'id': 'minecraft:ominous_trial_key'}]


def loot_tables():
    """`{prefix: [table names]}` from the pinned jar's vanilla data pack."""
    jar = zipfile.ZipFile(pin.inner_jar(pin.target()))
    out = {}
    for name in jar.namelist():
        if not name.startswith('data/minecraft/loot_table/') or not name.endswith('.json'):
            continue
        table = 'minecraft:' + name[len('data/minecraft/loot_table/'):-len('.json')]
        group = table.split('/', 1)[0].split(':')[1]
        out.setdefault(group, []).append(table)
    return out


def entity_types(tables):
    """`entities/<type>` tables → the victim's entity type (sheep colors handled apart)."""
    out = []
    for name in tables.get('entities', []):
        short = name.split('entities/', 1)[1]
        if '/' in short or short in ('sheep',):
            continue
        out.append('minecraft:' + short)
    return sorted(out)


def block_states(tables):
    """One state codec per `blocks/<name>` table (default state; the table binds by block)."""
    out = []
    for name in sorted(tables.get('blocks', [])):
        out.append({'id': 'minecraft:' + name.split('blocks/', 1)[1], 'properties': {}})
    return out


def spec(**kw):
    return {k: v for k, v in kw.items() if v is not None}


def killer(rng):
    """An attacker spec: a player with a weapon, or a mob."""
    roll = rng.random()
    if roll < 0.6:
        weapon = rng.choice(WEAPONS)
        return spec(player=True, equipment={'mainhand': weapon})
    mob = rng.choice(KILLERS)
    out = {'type': mob}
    if mob == 'minecraft:frog':
        out['components'] = {'minecraft:frog/variant': 'minecraft:' + rng.choice(FROGS)}
    if rng.random() < 0.5:
        out['equipment'] = {'mainhand': rng.choice(WEAPONS)}
    return out


def entity_cases(rng, types, count, sheep=True):
    cases = []
    for _ in range(count):
        victim_type = rng.choice(types)
        victim = {'type': victim_type}
        if rng.random() < 0.25:
            victim['on_fire'] = True
        if rng.random() < 0.2:
            victim['baby'] = True
        if rng.random() < 0.15:
            victim['equipment'] = {
                'head': {'id': 'minecraft:iron_helmet'},
                'mainhand': {'id': 'minecraft:iron_sword'},
            }
        if victim_type in ('minecraft:slime', 'minecraft:magma_cube'):
            victim['size'] = rng.choice([1, 2, 3, 4])
        if victim_type in ('minecraft:pillager', 'minecraft:vindicator', 'minecraft:evoker',
                           'minecraft:illusioner', 'minecraft:ravager', 'minecraft:witch'):
            if rng.random() < 0.4:
                victim['captain'] = True
        if rng.random() < 0.3:
            victim['vehicle'] = {'type': rng.choice(
                ['minecraft:chicken', 'minecraft:spider', 'minecraft:minecart'])}
        case = {'group': 'entity', 'victim': victim, 'seed': rng.randrange(-2**63, 2**63),
                'world_seed': rng.choice([0, 1, 12345])}
        killer_spec = killer(rng)
        is_player = 'player' in killer_spec
        kind = rng.random()
        if kind < 0.7:
            # A kill by the attacker (direct hit, `mobAttack`/`playerAttack`-like).
            case['source'] = {'type': rng.choice(
                ['minecraft:mob_attack', 'minecraft:generic', 'minecraft:player_attack']), 'entity': 'attacker'}
            case['attacker'] = killer_spec
        elif kind < 0.85:
            # Projectile: direct entity is the arrow, causing the killer.
            case['source'] = {'type': 'minecraft:arrow',
                              'entity': 'attacker',
                              'direct': {'type': 'minecraft:arrow'}}
            case['attacker'] = killer_spec
        else:
            # Environmental death: no attacker.
            case['source'] = {'type': rng.choice(['minecraft:generic', 'minecraft:on_fire',
                                                  'minecraft:lightning_bolt', 'minecraft:mob_attack'])}
        if is_player and rng.random() < 0.8:
            case['player'] = killer_spec
        cases.append(case)
    if sheep:
        cases += sheep_cases(rng)
    return cases


def sheep_cases(rng):
    """Sheep: every colour, sheared and not (`sheep/color` subtables through the entity table)."""
    cases = []
    for color in DYES:
        for sheared in (False, True):
            cases.append({'group': 'entity',
                          'victim': {'type': 'minecraft:sheep', 'sheared': sheared,
                                     'components': {'minecraft:sheep/color': color}},
                          'source': {'type': 'minecraft:mob_attack', 'entity': 'attacker'},
                          'attacker': {'player': True,
                                       'equipment': {'mainhand': WEAPONS[2]}},
                          'player': {'player': True},
                          'seed': rng.randrange(-2**63, 2**63)})
    return cases


def block_cases(rng, states, count):
    cases = []
    for state in rng.sample(states, min(count, len(states))):
        case = {'group': 'block', 'state': state,
                'seed': rng.randrange(-2**63, 2**63),
                'world_seed': rng.choice([0, 1, 12345])}
        roll = rng.random()
        if roll < 0.75:
            case['tool'] = rng.choice(TOOLS)
            if rng.random() < 0.4:
                case['breaker'] = {'player': True}
            elif rng.random() < 0.15:
                case['breaker'] = {'type': rng.choice(['minecraft:zombie', 'minecraft:arrow'])}
        elif roll < 0.85:
            case['explosion'] = rng.choice([2.0, 4.0, 6.0])
        cases.append(case)
    return cases


def chest_cases(rng, tables, count):
    chests = tables.get('chests', []) + tables.get('dispensers', []) + tables.get('pots', [])
    cases = []
    for _ in range(count):
        case = {'group': 'chest', 'table': rng.choice(chests),
                'seed': rng.choice([0, 0, rng.randrange(-2**63, 2**63)]),
                'world_seed': rng.choice([0, 1, 12345])}
        if rng.random() < 0.3:
            case['player'] = {'player': True, 'luck': rng.choice([0.0, 1.0, 5.0])}
        cases.append(case)
    return cases


def fishing_cases(rng, count):
    cases = []
    for _ in range(count):
        cases.append({'group': 'fishing',
                      'rod': {'id': 'minecraft:fishing_rod',
                              'ench': {'minecraft:luck_of_the_sea': rng.choice([0, 1, 2, 3]),
                                       'minecraft:lure': rng.choice([0, 1, 2, 3])}},
                      'luck': rng.choice([0, 1, 2, 3]),
                      'player_luck': rng.choice([0.0, 1.0]),
                      'open_water': rng.random() < 0.8,
                      'seed': rng.randrange(-2**63, 2**63),
                      'world_seed': rng.choice([0, 1, 12345])})
    return cases


def table_cases(rng, tables, count):
    """Named non-block/non-entity tables under their own param set (shearing, gift, gameplay, …)."""
    skip = {'blocks', 'entities', 'chests'}
    pool = [name for group, names in tables.items() if group not in skip for name in names
            if routed(name) is None]
    cases = []
    for _ in range(count):
        case = {'group': 'table', 'table': rng.choice(pool),
                'seed': rng.randrange(-2**63, 2**63),
                'world_seed': rng.choice([0, 1, 12345]),
                'this_entity': {'player': True},
                'tool': rng.choice(TOOLS),
                'state': {'id': 'minecraft:stone', 'properties': {}}}
        if rng.random() < 0.4:
            case['attacker'] = killer(rng)
        # Every table runs under a damage source (`charged_creeper/*` and the piglin tables require `damage_source`,
        # `LootParams.create` refuses a set without it): a mob attack by the killer when there is one, else generic.
        source = {'type': 'minecraft:generic'}
        if 'attacker' in case:
            source = {'type': 'minecraft:mob_attack', 'entity': 'attacker'}
        case['source'] = source
        cases.append(case)
    return cases


def routed(name):
    """The routed group of a loot table (its own param set in `make_case`), or `None` for the named-table path."""
    short = name.split(':', 1)[1]
    if short == 'gameplay/piglin_bartering':
        return 'barter'
    if short.startswith('archaeology/'):
        return 'archaeology'
    if short.startswith('spawners/'):
        return 'spawner'
    if short.startswith('gameplay/') and short.endswith(('_gift', 'sniffer_digging')):
        return 'gift'
    if short.startswith('chests/trial_chambers/reward'):
        return 'vault'
    return None


def routed_pairs(tables):
    """`(group, name)` for every table that has a routed group."""
    return [(routed(name), name) for names in tables.values() for name in names if routed(name)]


def gift_kind(name):
    """The giver a gift table is rolled for: the cat, the sniffer, or a villager (the hero gifts)."""
    return {'cat_morning_gift': 'minecraft:cat', 'sniffer_digging': 'minecraft:sniffer'}.get(
        name.split('/')[-1], 'minecraft:villager')


def make_case(rng, group, name):
    """One case of a routed group under vanilla's param set for it. Unseeded groups draw from the table's sequence."""
    seeds = {'world_seed': rng.choice([0, 1, 12345]),
             'level_seed': rng.choice([0, rng.randrange(-2**63, 2**63)])}
    if group == 'barter':
        return {'group': group, 'table': name, 'this_entity': {'type': 'minecraft:piglin'}, **seeds}
    if group == 'archaeology':
        return {'group': group, 'table': name,
                'user': {'player': True, 'luck': rng.choice([0.0, 1.0, 5.0])},
                'tool': rng.choice(BRUSHES), 'seed': rng.choice([0, rng.randrange(-2**63, 2**63)]), **seeds}
    if group == 'gift':
        giver = {'type': gift_kind(name), 'x': rng.choice([0.5, 3.25, -7.5]), 'z': rng.choice([0.5, -12.5])}
        return {'group': group, 'table': name, 'this_entity': giver, **seeds}
    if group == 'vault':
        return {'group': group, 'table': name,
                'player': {'player': True, 'luck': rng.choice([0.0, 1.0, 5.0])},
                'tool': rng.choice(TRIAL_KEYS), 'display': rng.random() < 0.5, **seeds}
    return {'group': 'spawner', 'table': name, **seeds}


def enchant_case(rng, group, name, enchant, ench):
    """The case for one enchanted table (see `enchant_cases`), or `None` when the enchant does not reach its group."""
    looting = enchant == 'looting'
    seed = rng.randrange(-2**63, 2**63)
    world = rng.choice([0, 1, 12345])
    if group == 'blocks':
        if looting:
            return None
        tool = {'id': 'minecraft:diamond_pickaxe', 'ench': ench}
        state = {'id': 'minecraft:' + name.split('blocks/', 1)[1], 'properties': {}}
        return {'group': 'block', 'state': state, 'tool': tool, 'seed': seed, 'world_seed': world}
    weapon = {'id': 'minecraft:diamond_sword', 'ench': ench} if looting else {'id': 'minecraft:iron_sword'}
    tool = {'id': 'minecraft:diamond_pickaxe'} if looting else {'id': 'minecraft:diamond_pickaxe', 'ench': ench}
    killer = {'player': True, 'equipment': {'mainhand': weapon}}
    if group == 'entities' and looting:
        victim = name.split('entities/', 1)[1]
        if '/' not in victim and victim != 'sheep':
            return {'group': 'entity', 'victim': {'type': 'minecraft:' + victim},
                    'source': {'type': 'minecraft:player_attack', 'entity': 'attacker'},
                    'attacker': killer, 'player': killer, 'seed': seed, 'world_seed': world}
    return {'group': 'table', 'table': name, 'seed': seed, 'world_seed': world,
            'this_entity': {'player': True}, 'tool': tool,
            'state': {'id': 'minecraft:stone', 'properties': {}},
            'attacker': killer, 'source': {'type': 'minecraft:mob_attack', 'entity': 'attacker'}}


def enchant_cases(tables, rng):
    """`--enchant`: every table that reads fortune, looting or silk touch, once per level (fortune and looting 1-3,
    silk touch 1), read from the pinned jar. Block tables get the enchanted tool, `entities/<type>` tables the
    enchanted sword of a player kill, and any other named table both under the generic named-table params."""
    jar = zipfile.ZipFile(pin.inner_jar(pin.target()))
    out = []
    for group, names in tables.items():
        if group in ('chests', 'dispensers', 'pots'):
            continue
        for name in names:
            if routed(name):
                continue
            short = name.split(':', 1)[1]
            text = jar.read('data/minecraft/loot_table/' + short + '.json').decode('utf-8')
            for enchant in sorted(set(re.findall(r'minecraft:(fortune|looting|silk_touch)\b', text))):
                for level in ([1] if enchant == 'silk_touch' else [1, 2, 3]):
                    case = enchant_case(rng, group, name, enchant, {'minecraft:' + enchant: level})
                    if case is not None:
                        out.append(case)
    return out



def cover_cases(seed, tables, enchant=False):
    """Every jar loot table evaluated once under `seed` (`--cover`): each block state, each entity type (and each
    `entities/*` subtable through the named-table path), each chest/dispenser/pot table, the fishing table and each
    remaining named table, all under their own group's generator."""
    rng = random.Random(seed)
    out = block_cases(rng, block_states(tables), len(block_states(tables)))
    for victim in entity_types(tables):
        out += entity_cases(rng, [victim], 1, sheep=False)
    out += sheep_cases(rng)
    for name in tables.get('chests', []) + tables.get('dispensers', []) + tables.get('pots', []):
        out += chest_cases(rng, {'chests': [name]}, 1)
    out += fishing_cases(rng, 1)
    skip = {'blocks', 'entities', 'chests', 'dispensers', 'pots'}
    for group, names in tables.items():
        if group in skip:
            continue
        for name in names:
            if routed(name) is None:
                out += table_cases(rng, {group: [name]}, 1)
    for name in tables.get('entities', []):
        short = name.split('entities/', 1)[1]
        if '/' in short or short == 'sheep':
            out += table_cases(rng, {'subtable': [name]}, 1)
    for group, name in routed_pairs(tables):
        out.append(make_case(rng, group, name))
    if enchant:
        out += enchant_cases(tables, rng)
    return out


def cases(count, seed, only):
    rng = random.Random(seed)
    tables = loot_tables()
    out = []
    per = max(1, count // 5)
    if only in (None, 'block'):
        out += block_cases(rng, block_states(tables), per * 3)
    if only in (None, 'entity'):
        out += entity_cases(rng, entity_types(tables), per)
    if only in (None, 'chest'):
        out += chest_cases(rng, tables, per)
    if only in (None, 'fishing'):
        out += fishing_cases(rng, per)
    if only in (None, 'table'):
        out += table_cases(rng, tables, per)
    pairs = routed_pairs(tables)
    for group in ROUTED:
        names = [name for g, name in pairs if g == group]
        if names and only in (None, group):
            out += [make_case(rng, group, rng.choice(names)) for _ in range(per)]
    if only is None:
        rng.shuffle(out)
        out = out[:count]
    return out


def differential_with_retry(build, cases_path, attempts=3):
    """Run the differential, rerunning when the oracle JVM itself dies: a SIGSEGV inside G1 marking was seen once on the
    same inputs (a JVM crash, not a behaviour diff). A mismatch (`AssertionError`) is never retried."""
    for attempt in range(1, attempts + 1):
        try:
            return oracle.differential('loot-parity', 'VanillaLootOracle', 'loot', build, cases_path)
        except SystemExit as error:
            text = str(error).splitlines()[0] if str(error) else ''
            crashed = any(f'failed ({code})' in text for code in (-11, 134, 139))
            if not crashed or attempt == attempts:
                raise
            print(f'oracle JVM died (attempt {attempt}/{attempts}): {text}; rerunning', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=400, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--seeds', help='comma-separated seeds for --cover (default: --seed)')
    parser.add_argument('--cover', action='store_true',
                        help='one case per jar loot table per seed (ignores --count)')
    parser.add_argument('--enchant', action='store_true',
                        help='with --cover: the fortune/looting/silk-touch sweep over every table that reads them')
    parser.add_argument('--only', choices=['block', 'entity', 'chest', 'fishing', 'table', *ROUTED],
                        help='one table group')
    parser.add_argument('--build', help='work directory (default: .local/parity/loot-parity)')
    args = parser.parse_args()
    if args.enchant and not args.cover:
        parser.error('--enchant needs --cover')
    if args.cover:
        seeds = [int(s) for s in args.seeds.split(',')] if args.seeds else [args.seed]
        generated = [c for s in seeds for c in cover_cases(s, loot_tables(), args.enchant)]
    else:
        generated = cases(args.count, args.seed, args.only)
    build = Path(args.build) if args.build else oracle.CACHE / 'loot-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    differing = 0
    try:
        matched, left, right = differential_with_retry(build, cases_path)
    except AssertionError as error:
        oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
        probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
        left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
        differing = sum(1 for a, b in zip(left, right) if a != b)
        print(f'{release}: VanillaLootOracle / parity-probe loot')
        print(oracle.explain(build, generated, left, right))
        print(f'{error}')
    total = len(generated)
    oracle_errors = sum(1 for a in left if a and a[0].startswith('oracle error'))
    probe_errors = sum(1 for a in right if a and a[0].startswith('error'))
    groups = {}
    for i, c in enumerate(generated):
        g = c.get('group', '?')
        ok = i < len(left) and i < len(right) and left[i] == right[i]
        groups.setdefault(g, [0, 0])
        groups[g][1] += 1
        groups[g][0] += 1 if ok else 0
    print(f'{release}: VanillaLootOracle / parity-probe loot')
    for g in sorted(groups):
        ok, n = groups[g]
        print(f'  {g}: {ok}/{n}')
    print(f'{total - differing}/{total} compared cases match '
          f'({differing} behaviour mismatches, {oracle_errors} oracle errors, {probe_errors} probe errors)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
