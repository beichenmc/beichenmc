#!/usr/bin/env python3
"""Compare vanilla explosions with beichen-world's explosion rules, for the same RNG state.

Three case kinds, all run through the real `ServerExplosion` of the pinned release
(`VanillaExplosionOracle`) and through `parity-probe explosion`:

- `blocks`: random block columns of mixed materials (stone, dirt, wood, obsidian, water, lava, TNT,
  rails, nether portal, bedrock ...), an explosion at a random point with a random power, interaction,
  fire flag and calculator (default, wind charge, breeze wind charge, used-portal TNT, respawn anchor,
  primed TNT minecart, dangerous wither skull). Compared: the exact `calculateExplodedPositions` list
  (order included: it is the `HashSet` iteration order) and the level random after it.
- `entities`: the same calculators over a few real entities (zombies with their knockback resistance,
  item stacks, experience orbs, primed TNT) placed around the blast behind a random wall of blocks.
  Compared per entity: bounding box, exposure (`getSeenPercent`), damage, knockback and whether the
  entity was destroyed.
- `blast`: the live server driver in the Nether, using large fireball, TNT, regular/charged creeper and
  bed blast parameters. Compare ray and block-interaction order, destroyed blocks, new fire states,
  merged drops, nearby entities and the level RNG after the blast.

    tools/parity/test_explosion_parity.py --count 400 --seed 7
    tools/parity/test_explosion_parity.py --only entities --count 200
    tools/parity/test_explosion_parity.py --only blast --count 300 --seed 7
"""
import random
try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

PALETTE = [
    'stone', 'stone', 'dirt', 'oak_planks', 'oak_log', 'obsidian', 'crying_obsidian', 'water', 'water', 'lava', 'tnt',
    'netherrack', 'bedrock', 'glass', 'iron_block', 'rail', 'powered_rail', 'nether_portal', 'sand', 'gravel', 'cobweb',
    'oak_leaves', 'end_stone', 'copper_block', 'magma_block', 'oak_door', 'oak_fence', 'chest',
]
CALCULATORS = ['default', 'default', 'default', 'wind', 'breeze', 'portal', 'anchor', 'minecart', 'wither']
INTERACTIONS = ['keep', 'destroy', 'decay', 'trigger']
KINDS = ['zombie', 'zombie', 'item', 'orb', 'tnt']
KB_RESISTANCE = [0.0, 0.0, 0.25, 0.5, 1.0]


def palette(facts):
    names = [n for n in ('minecraft:' + p for p in PALETTE) if n in facts.by_block]
    if not names:
        raise SystemExit('no explosion palette block in the pinned release')
    return names


def pick_state(facts, rng, names):
    return rng.choice(facts.by_block[rng.choice(names)])


def block_cases(facts, rng, count, names):
    rail = facts.by_block.get('minecraft:rail')
    for _ in range(count):
        cells = []
        for x in range(-6, 7):
            for y in range(-6, 7):
                for z in range(-6, 7):
                    if rng.random() < 0.55:
                        cells.append([x, y, z, pick_state(facts, rng, names)])
        center = [rng.uniform(-2.0, 2.0), rng.uniform(-2.0, 2.0), rng.uniform(-2.0, 2.0)]
        calc = rng.choice(CALCULATORS)
        h.put(cells, [0, 0, 0], pick_state(facts, rng, names))
        if calc == 'minecart' and rail:
            # Rails under and beside the blast, which a primed cart's explosion ignores.
            for x in range(-1, 2):
                h.put(cells, [x, -1, 0], rng.choice(rail))
        yield {
            'seed': rng.randrange(1 << 40), 'time': rng.randrange(0, 100000), 'mode': 'blocks', 'kind': 'blocks',
            'pos': [0, 0, 0], 'cells': cells,
            'explosion': {
                'mode': 'blocks', 'center': center, 'radius': round(rng.uniform(0.5, 6.0), 3),
                'fire': rng.random() < 0.4, 'calc': calc, 'interaction': rng.choice(INTERACTIONS),
                'anchor': [int(c // 1) for c in center], 'water': rng.random() < 0.5,
                'source': [c + rng.uniform(-0.5, 0.5) for c in center],
            },
        }


def entity_cases(facts, rng, count, names, air):
    solid = [n for n in names if n not in ('minecraft:water', 'minecraft:lava')] or names
    for _ in range(count):
        cells = []
        for x in range(-6, 7):
            for y in range(-6, 7):
                for z in range(-6, 7):
                    if rng.random() < 0.18:
                        cells.append([x, y, z, rng.choice(facts.by_block[rng.choice(solid)])])
        center = [rng.uniform(-1.0, 1.0), rng.uniform(-1.0, 1.0), rng.uniform(-1.0, 1.0)]
        # The origin cell is air: `describe_case` names the block under test, and air leaves the world empty.
        h.put(cells, [0, 0, 0], air)
        entities = []
        for _ in range(rng.randrange(1, 5)):
            kind = rng.choice(KINDS)
            at = [c + rng.uniform(-3.0, 3.0) for c in center]
            entities.append({'kind': kind, 'pos': at, 'kb_resistance': rng.choice(KB_RESISTANCE)})
        yield {
            'seed': rng.randrange(1 << 40), 'time': rng.randrange(0, 100000), 'mode': 'entities', 'kind': 'entities',
            'pos': [0, 0, 0], 'cells': cells,
            'explosion': {
                'mode': 'entities', 'center': center, 'radius': round(rng.uniform(1.0, 4.0), 3),
                'fire': False, 'calc': rng.choice(CALCULATORS), 'interaction': rng.choice(INTERACTIONS),
                'anchor': [int(c // 1) for c in center], 'water': rng.random() < 0.5,
                'source': [c + rng.uniform(-0.5, 0.5) for c in center], 'entities': entities,
            },
        }


def blast_cases(facts, rng, count):
    # The specific sources supply these radii and fire flags, not the ray calculator.
    sources = ('fireball', 'tnt', 'creeper', 'charged_creeper', 'bed')
    floors = ('netherrack', 'stone', 'soul_soil', 'dirt')
    debris = ('netherrack', 'dirt', 'oak_planks', 'glass', 'stone')
    state = lambda name: facts.defaults['minecraft:' + name]
    for index in range(count):
        source = sources[index % len(sources)]
        radius = (1.0, 4.0, 3.0, 6.0, 5.0)[index % len(sources)]
        center = [0.5, 66.5 if source == 'bed' else 66.0, 0.5]
        if source not in ('bed', 'tnt'):
            center[0] += rng.uniform(-0.4, 0.4)
            center[2] += rng.uniform(-0.4, 0.4)
        cells = []
        for x in range(-7, 8):
            for z in range(-7, 8):
                cells.extend(([x, 64, z, state('bedrock')], [x, 65, z, state(rng.choice(floors))]))
                if (x != 0 or z != 0) and rng.random() < 0.19:
                    cells.append([x, 66, z, state(rng.choice(debris))])
        entities = [
            {'kind': kind, 'pos': [x + 0.5, 66.0, z + 0.5]}
            for kind, x, z in (('item', -1, 0), ('item', 4, 2), ('tnt', 1, 0), ('tnt', -6, 2))
        ]
        yield {
            'seed': rng.randrange(1 << 40), 'dimension': 'minecraft:the_nether',
            'mode': 'blast', 'kind': source, 'pos': [0, 66, 0], 'cells': cells,
            'explosion': {
                'mode': 'blast', 'center': center, 'radius': radius, 'source_kind': source,
                'fire': source in ('fireball', 'bed'), 'calc': 'default',
                'interaction': 'destroy' if source == 'tnt' else 'decay', 'entities': entities,
            },
        }


def cases(facts, count, seed, only):
    rng = random.Random(seed)
    names = palette(facts)
    air = facts.defaults['minecraft:air']
    kinds = [only] if only else ['blocks', 'entities', 'blast']
    # Keep the requested sample size, including a final partial group.
    per, extra = divmod(count, len(kinds))
    counts = {kind: per + (1 if index < extra else 0) for index, kind in enumerate(kinds)}
    out = []
    if 'blocks' in kinds:
        out.extend(block_cases(facts, rng, counts['blocks'], names))
    if 'entities' in kinds:
        out.extend(entity_cases(facts, rng, counts['entities'], names, air))
    if 'blast' in kinds:
        out.extend(blast_cases(facts, rng, counts['blast']))
    return out


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaExplosionOracle', probe='explosion')
    args = parser.parse_args()
    if args.only not in (None, 'blocks', 'entities', 'blast'):
        raise SystemExit("--only takes 'blocks', 'entities' or 'blast'")
    facts = h.load_facts()
    differing = h.execute('explosion-parity', cases(facts, args.count, args.seed, args.only), args, facts,
                          group=lambda case: case['kind'] + ' ' + case['explosion']['calc'])
    h.finish(differing)


if __name__ == '__main__':
    main()
