#!/usr/bin/env python3
"""Compare vanilla recipe results with beichen's recipe lookups, case by case.

The cases come from the pinned release's own datapack (the server jar's inner data pack): every recipe is turned
into one clean input and one noisy input, then random cases fill up to `--count`.

* `craft`: 2x2 and 3x3 grids built from a shaped recipe's pattern (placed, sometimes mirrored, with extra items,
  missing items, wrong counts) or from a shapeless recipe's ingredients; other crafting recipes (special recipes,
  dye, transmute, imbue, decorated pot) get items drawn from their own JSON. Stacks carry the components the
  harness models: damage, enchantments (stored on an enchanted book), a potion and a dyed colour.
  Output: result, the recipe id and the remaining items of every slot (`getRemainingItems`).
* `cook`: a cooking recipe's input (furnace, blast furnace, smoker, campfire): result, cooking time and XP bits.
* `stonecut`: a stonecutting recipe's input: result and recipe id.
* `smith`: a smithing trim or transform recipe's template, base and addition: result and recipe id.

The oracle is `VanillaRecipeOracle.java` (`RecipeManager.getRecipeFor` over the datapack recipes, `assemble`,
`getRemainingItems`); the probe is `parity-probe recipe`, which runs `beichen-menu`'s `find_crafting`,
`remaining_items`, `find_cooking`, `select_by_input` and `find_smithing` on the same stacks. Stacks are compared as
`ParityData.canon` text of `ItemStack.CODEC`. Not generated: map cloning and extending (vanilla reads the saved map
data from a level), written books (book cloning), banner patterns and fireworks (no component spec yet). The
report gives pass/total; exit status is 1 on any difference.

    tools/parity/test_recipe_parity.py --count 3000 --seed 7
"""
import argparse
import json
import random
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

SKIP_KEYS = {'type', 'result', '_id', 'group', 'category', 'book_category', 'cookingtime', 'experience'}
# Items that carry durability, for the damage component (vanilla clamps damage to the maximum, so the harness
# only damages items that have one).
DAMAGEABLE = ('_sword', '_pickaxe', '_axe', '_shovel', '_hoe', '_helmet', '_chestplate', '_leggings', '_boots',
              'bow', 'crossbow', 'shield', 'fishing_rod', 'shears', 'flint_and_steel', 'trident', 'mace', 'elytra',
              'carrot_on_a_stick', 'brush')
ENCHANTS = ['minecraft:sharpness', 'minecraft:efficiency', 'minecraft:unbreaking', 'minecraft:mending',
            'minecraft:protection', 'minecraft:thorns', 'minecraft:fortune', 'minecraft:looting', 'minecraft:power',
            'minecraft:infinity', 'minecraft:multishot', 'minecraft:piercing', 'minecraft:quick_charge',
            'minecraft:aqua_affinity', 'minecraft:feather_falling']
POTIONS = ['minecraft:healing', 'minecraft:strong_swiftness', 'minecraft:long_regeneration', 'minecraft:water',
           'minecraft:awkward', 'minecraft:mundane', 'minecraft:night_vision', 'minecraft:strong_healing',
           'minecraft:thick', 'minecraft:slowness']
COOKING = {'minecraft:smelting': 'smelting', 'minecraft:blasting': 'blasting', 'minecraft:smoking': 'smoking',
           'minecraft:campfire_cooking': 'campfire'}
SMITHING = ('minecraft:smithing_trim', 'minecraft:smithing_transform')
CRAFTING_SHAPED = 'minecraft:crafting_shaped'
CRAFTING_SHAPELESS = 'minecraft:crafting_shapeless'


def load_datapack(release):
    """`({recipe id: json}, {item tag id: json})` from the pinned release's inner data pack."""
    jar = pin.inner_jar(release)
    recipes = {k: json.loads(v) for k, v in oracle._jar_text(jar, 'data/minecraft/recipe/').items()}
    tags = {k: json.loads(v) for k, v in oracle._jar_text(jar, 'data/minecraft/tags/item/').items()}
    return recipes, tags


class Datapack:
    def __init__(self, recipes, tags):
        self.recipes = recipes
        self.tags = tags
        self._members = {}
        self.pool = sorted({item for tag in tags for item in self.tag_members(tag)})

    def tag_members(self, tag, seen=()):
        tag = tag.removeprefix('#')
        if tag in self._members:
            return self._members[tag]
        if tag in seen or tag not in self.tags:
            return []
        out = []
        for value in self.tags[tag].get('values', []):
            name = value if isinstance(value, str) else value.get('id', '')
            if name.startswith('#'):
                out.extend(self.tag_members(name, seen + (tag,)))
            else:
                out.append(name)
        self._members[tag] = sorted(set(out))
        return self._members[tag]

    def resolve(self, ingredient):
        """Item ids an ingredient accepts (string, `#tag`, list or `{item}`/`{tag}` object)."""
        if isinstance(ingredient, str):
            return self.tag_members(ingredient) if ingredient.startswith('#') else [ingredient]
        if isinstance(ingredient, list):
            return [item for part in ingredient for item in self.resolve(part)]
        if isinstance(ingredient, dict):
            if 'item' in ingredient:
                return self.resolve(ingredient['item'])
            if 'tag' in ingredient:
                return self.tag_members('#' + ingredient['tag'])
        return []

    def ids_in(self, obj, out):
        """Every item id a recipe's JSON names outside its result, for the generic crafting inputs."""
        if isinstance(obj, dict):
            for key, value in obj.items():
                if key not in SKIP_KEYS:
                    self.ids_in(value, out)
        elif isinstance(obj, list):
            for value in obj:
                self.ids_in(value, out)
        elif isinstance(obj, str) and obj.startswith(('minecraft:', '#minecraft:')):
            out.extend(self.resolve(obj))
        return out


def decorate(rng, item, count):
    """A stack spec for `item` with the components the harness models, sometimes."""
    spec = {'item': item, 'count': count}
    if item.endswith(DAMAGEABLE) and rng.random() < 0.3:
        spec['damage'] = rng.randint(1, 40)
    if rng.random() < 0.12:
        spec['enchants'] = {name: rng.randint(1, 3) for name in rng.sample(ENCHANTS, rng.randint(1, 2))}
    if ('potion' in item or 'arrow' in item) and rng.random() < 0.5:
        spec['potion'] = rng.choice(POTIONS)
    if item.startswith('minecraft:leather_') and rng.random() < 0.5:
        spec['color'] = rng.randint(0, 0xFFFFFF)
    return spec


def noisy(rng, pack, slots):
    """Random edits of a grid: a foreign item, a missing item, an extra item, a wrong count."""
    roll = rng.random()
    filled = [i for i, s in enumerate(slots) if s is not None]
    empty = [i for i, s in enumerate(slots) if s is None]
    if roll < 0.25 and filled:
        slots[rng.choice(filled)] = decorate(rng, rng.choice(pack.pool), 1)
    elif roll < 0.45 and filled:
        slots[rng.choice(filled)] = None
    elif roll < 0.7 and empty:
        slots[rng.choice(empty)] = decorate(rng, rng.choice(pack.pool), 1)
    elif roll < 0.85 and filled:
        spec = slots[rng.choice(filled)]
        spec['count'] = rng.randint(2, 4)
    return slots


def grid_case(rng, pack, recipe, clean):
    """A crafting case for one recipe; `clean` keeps the grid exactly as the recipe describes it."""
    kind = recipe.get('type')
    if kind == CRAFTING_SHAPED:
        pattern = recipe['pattern']
        keys = recipe['key']
        height, width = len(pattern), len(pattern[0])
        size = 2 if width <= 2 and height <= 2 and rng.random() < 0.5 else 3
        cells = [None] * (size * size)
        dx, dy = rng.randint(0, size - width), rng.randint(0, size - height)
        mirror = rng.random() < 0.25
        for y, row in enumerate(pattern):
            for x, char in enumerate(row):
                if char == ' ':
                    continue
                options = pack.resolve(keys[char]) or pack.pool
                col = (width - 1 - x) if mirror else x
                cells[(y + dy) * size + (col + dx)] = decorate(rng, rng.choice(options), 1 if rng.random() < 0.9 else rng.randint(2, 3))
    elif kind == CRAFTING_SHAPELESS:
        size = 3 if len(recipe['ingredients']) > 4 or rng.random() < 0.5 else 2
        cells = [None] * (size * size)
        spots = rng.sample(range(size * size), len(recipe['ingredients']))
        for spot, ingredient in zip(spots, recipe['ingredients']):
            options = pack.resolve(ingredient) or pack.pool
            cells[spot] = decorate(rng, rng.choice(options), 1)
    else:
        candidates = pack.ids_in(recipe, []) or pack.pool
        size = 3
        cells = [None] * (size * size)
        for spot in rng.sample(range(size * size), rng.randint(2, 4)):
            cells[spot] = decorate(rng, rng.choice(candidates), 1)
    if not clean:
        cells = noisy(rng, pack, cells)
    return {'op': 'craft', 'w': size, 'h': size, 'slots': cells}


def single_case(rng, pack, recipe, op, clean):
    """A cooking, stonecutting or smithing case: its ingredient or each of its slots."""
    if op == 'smith':
        slots = {}
        for key in ('template', 'base', 'addition'):
            options = pack.resolve(recipe[key]) if key in recipe else []
            slots[key] = decorate(rng, rng.choice(options), 1) if options and rng.random() < 0.9 else None
        if not clean and rng.random() < 0.5:
            slots[rng.choice(['template', 'base', 'addition'])] = None
        return {'op': 'smith', **slots}
    options = pack.resolve(recipe['ingredient']) or pack.pool
    item = decorate(rng, rng.choice(options), 1)
    if not clean and rng.random() < 0.3:
        item = decorate(rng, rng.choice(pack.pool), rng.randint(1, 3))
    if op == 'cook':
        return {'op': 'cook', 'kind': COOKING[recipe['type']], 'item': item}
    return {'op': 'stonecut', 'item': item}


def cases(pack, count, seed):
    """Every recipe twice (clean, then noisy), then random cases of every op up to `count`."""
    rng = random.Random(seed)
    out = []
    for recipe_id in sorted(pack.recipes):
        recipe = pack.recipes[recipe_id]
        kind = recipe.get('type')
        for clean in (True, False):
            if kind in (CRAFTING_SHAPED, CRAFTING_SHAPELESS) or (kind or '').startswith('minecraft:crafting_'):
                out.append(grid_case(rng, pack, recipe, clean))
            elif kind in COOKING:
                out.append(single_case(rng, pack, recipe, 'cook', clean))
            elif kind == 'minecraft:stonecutting':
                out.append(single_case(rng, pack, recipe, 'stonecut', clean))
            elif kind in SMITHING:
                out.append(single_case(rng, pack, recipe, 'smith', clean))
    crafting = [r for r in pack.recipes.values() if (r.get('type') or '').startswith('minecraft:crafting_')]
    cooking = [r for r in pack.recipes.values() if r.get('type') in COOKING]
    stonecut = [r for r in pack.recipes.values() if r.get('type') == 'minecraft:stonecutting']
    smithing = [r for r in pack.recipes.values() if r.get('type') in SMITHING]
    while len(out) < count:
        roll = rng.random()
        if roll < 0.6:
            out.append(grid_case(rng, pack, rng.choice(crafting), rng.random() < 0.4))
        elif roll < 0.75 and cooking:
            out.append(single_case(rng, pack, rng.choice(cooking), 'cook', rng.random() < 0.4))
        elif roll < 0.9 and stonecut:
            out.append(single_case(rng, pack, rng.choice(stonecut), 'stonecut', rng.random() < 0.4))
        elif smithing:
            out.append(single_case(rng, pack, rng.choice(smithing), 'smith', rng.random() < 0.4))
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=3000, help='cases to generate (every recipe is covered first)')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/recipe-parity-<seed>)')
    args = parser.parse_args()
    release = pin.target()
    recipes, tags = load_datapack(release)
    pack = Datapack(recipes, tags)
    generated = cases(pack, args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'recipe-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    try:
        oracle.differential('recipe-parity', 'VanillaRecipeOracle', 'recipe', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaRecipeOracle / parity-probe recipe (seed {args.seed}, {len(recipes)} recipes)')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
