"""Semantic evidence for a running SMP world. Never compare truncated display strings."""
from collections import Counter
import json


def same_attributes(a, b):
    """The registry keys, modifier values and multiplicity matter, not iteration order."""
    def by_id(rows):
        if not isinstance(rows, list) or not all(isinstance(r, dict) and isinstance(r.get('id'), str) for r in rows):
            return None
        result = {r['id']: r for r in rows}
        return result if len(result) == len(rows) else None
    old = by_id(a)
    return old is not None and old == by_id(b)


def advances(a, b, elapsed):
    return (type(a) is int and type(b) is int and elapsed is not None
            and 0 <= a <= b <= a + elapsed)


def entity_drift(key, a, b, elapsed):
    if key not in a or key not in b or a.get('id') != b.get('id'):
        return None
    if key == 'attributes' and same_attributes(a[key], b[key]):
        return 'attribute order'
    if key == 'Brain' and a['id'] in ('minecraft:nautilus', 'minecraft:zombie_nautilus'):
        old, new = a[key], b[key]
        if isinstance(old, dict) and isinstance(new, dict):
            before, after = old.get('memories'), new.get('memories')
            timer = 'minecraft:attack_target_cooldown'
            if isinstance(before, dict) and isinstance(after, dict):
                x, y = before.get(timer), after.get(timer)
                if (isinstance(x, dict) and isinstance(y, dict)
                        and advances(y.get('value'), x.get('value'), elapsed)
                        and {**x, 'value': y['value']} == y
                        and {**old, 'memories': {**before, timer: y}} == new):
                    return 'nautilus cooldown'
    if key == 'EggLayTime' and a['id'] == 'minecraft:chicken' and advances(b[key], a[key], elapsed):
        return 'egg countdown'
    if key == 'TicksSincePollination' and a['id'] == 'minecraft:bee' and advances(a[key], b[key], elapsed):
        return 'pollination clock'
    if (key == 'OnGround' and a.get('Pos') != b.get('Pos') and a.get('Pos') and b.get('Pos')
            and a[key] in (['b', 0], ['b', 1]) and b[key] in (['b', 0], ['b', 1])):
        return 'moving entity ground contact'
    return None


def block_entity_equivalent(a, b, elapsed):
    """Only ignore proven clock motion, never the surrounding compound."""
    if a == b:
        return True
    if a.get('id') != b.get('id') or a.keys() != b.keys():
        return False
    kind = a.get('id')
    if kind == 'minecraft:end_gateway':
        x, y = a.get('Age'), b.get('Age')
        if not (isinstance(x, list) and isinstance(y, list) and len(x) == len(y) == 2
                and x[0] == y[0] == 'l' and advances(x[1], y[1], elapsed)):
            return False
        return {**a, 'Age': y} == b
    if kind == 'minecraft:beehive':
        old, new = a.get('bees'), b.get('bees')
        if not isinstance(old, list) or not isinstance(new, list) or len(old) != len(new):
            return False
        for x, y in zip(old, new):
            if not advances(x.get('ticks_in_hive'), y.get('ticks_in_hive'), elapsed):
                return False
            if {**x, 'ticks_in_hive': y['ticks_in_hive']} != y:
                return False
        return {**a, 'bees': new} == b
    return False


def same_block_entities(old, new, elapsed):
    if not isinstance(old, list) or not isinstance(new, list) or len(old) != len(new):
        return False
    def pos(be):
        return be['x'], be['y'], be['z']
    before = {pos(be): be for be in old}
    if len(before) != len(old):
        return False
    for be in new:
        previous = before.pop(pos(be), None)
        if previous is None or not block_entity_equivalent(previous, be, elapsed):
            return False
    return True


def equivalent(label, key, a, b, elapsed):
    path = label.replace('\\', '/')
    if path.startswith('players/data/') and path.endswith('.dat'):
        if key == 'attributes' and same_attributes(a, b):
            return 'attribute order'
        if (key in ('recipeBook/recipes', 'recipeBook/toBeDisplayed')
                and isinstance(a, list) and isinstance(b, list)
                and all(isinstance(x, str) for rows in (a, b) for x in rows) and Counter(a) == Counter(b)):
            return 'recipe order'
        if key == 'warden_spawn_tracker/ticks_since_last_warning' and advances(a, b, elapsed):
            return 'warning clock'
    if path.endswith('/data/minecraft/chunk_tickets.dat') and key == 'data/tickets':
        if isinstance(a, list) and isinstance(b, list):
            def tickets(rows):
                return Counter(json.dumps(row, sort_keys=True) for row in rows)
            if tickets(a) == tickets(b):
                return 'ticket order'
    if (path == 'data/minecraft/wandering_trader.dat' and key == 'data/spawn_delay'
            and advances(b, a, elapsed)):
        return 'wandering trader countdown'
    if (path == 'data/minecraft/world_clocks.dat' and key.startswith('data/minecraft:')
            and key.endswith('/total_ticks') and advances(a, b, elapsed)):
        return 'world clock'
    if '/region/' in path and '.mca#' in path:
        if key == 'InhabitedTime' and advances(a, b, elapsed):
            return 'inhabited clock'
        if key == 'block_entities' and same_block_entities(a, b, elapsed):
            return 'block entity order or clock'
    return None


def same_sparse_sky(old, new):
    """Compare every sky nibble, including layers implied by a sparse column.

    A missing layer reads the bottom 16x16 plane of the next stored layer
    above it, or 15 above the last layer. No other section data may differ.
    """
    if len(old) != len(new):
        return False
    changed = False
    rows = {}
    for a, b in zip(old, new):
        height = a.get('Y')
        if (not isinstance(height, list) or len(height) != 2 or height[0] != 'b'
                or type(height[1]) is not int or height[1] in rows or b.get('Y') != height):
            return False
        rows[height[1]] = a, b
    above = None
    for y in sorted(rows, reverse=True):
        a, b = rows[y]
        sky = a.get('SkyLight')
        if ('SkyLight' in a) != ('SkyLight' in b):
            full, sparse = (a, b) if 'SkyLight' in a else (b, a)
            sky = full['SkyLight']
            if ('block_states' not in sparse or len(full) != len(sparse) + 1
                    or any(k not in full or full[k] != v for k, v in sparse.items())):
                return False
            changed = True
        elif a != b:
            return False
        elif 'SkyLight' not in a:
            continue
        if (not isinstance(sky, list) or len(sky) != 2 or sky[0] != 'B'
                or not isinstance(sky[1], list) or len(sky[1]) != 2048):
            return False
        data = sky[1]
        if ('SkyLight' in a) != ('SkyLight' in b):
            if any(type(v) is not int or not -128 <= v <= 127
                   or v != (above[i % 128] if above is not None else -1)
                   for i, v in enumerate(data)):
                return False
        else:
            above = data
    return changed


def raised_heightmap(old, new, heights):
    """Check all 256 nine-bit columns, including unused bits in the last word.

    Only an air-to-solid placement can explain raising a column. The caller
    proves those placements from the full decoded before/after sections.
    """
    if not heights:
        return False
    for packed in (old, new):
        if not (isinstance(packed, list) and len(packed) == 2 and packed[0] == 'L'
                and isinstance(packed[1], list) and len(packed[1]) == 37
                and all(type(w) is int and -(1 << 63) <= w < (1 << 63) for w in packed[1])):
            return False
    expected = old[1].copy()
    for col, height in heights.items():
        word, slot = divmod(col, 7)
        shift = slot * 9
        if not 0 <= col < 256 or not 1 <= height <= 511:
            return False
        previous = (expected[word] >> shift) & 511
        if previous < height:
            expected[word] += (height - previous) << shift
    return expected == new[1] and old != new


def _blocks(packed):
    palette = packed['palette']
    if not palette:
        raise ValueError('empty block palette')
    if len(palette) == 1:
        for _ in range(4096):
            yield palette[0]
        return
    bits = max(4, (len(palette) - 1).bit_length())
    per_word = 64 // bits
    kind, words = packed['data']
    if kind != 'L' or len(words) != (4096 + per_word - 1) // per_word:
        raise ValueError('invalid packed section length or type')
    mask = (1 << bits) - 1
    for index in range(4096):
        word, slot = divmod(index, per_word)
        yield palette[(words[word] >> (slot * bits)) & mask]


def section_changes(old, new, cx, cz):
    """Make section-level failures actionable without discarding light/biome differences."""
    left, right = ({s['Y'][1]: s for s in rows} for rows in (old, new))
    if len(left) != len(old) or len(right) != len(new):
        raise ValueError('duplicate section height')
    changes = Counter()
    first = None
    for y in sorted(left.keys() | right.keys()):
        if y not in left or y not in right:
            changes['added section' if y in right else 'removed section'] += 1
            continue
        x, z = left[y], right[y]
        for field in x.keys() | z.keys():
            if x.get(field) == z.get(field):
                continue
            changes[field] += 1
            if field != 'block_states' or field not in x or field not in z:
                continue
            for i, (a, b) in enumerate(zip(_blocks(x[field]), _blocks(z[field]))):
                if a == b:
                    continue
                if first is None:
                    first = {'pos': [cx * 16 + (i & 15), y * 16 + (i >> 8), cz * 16 + ((i >> 4) & 15)],
                             'before': a, 'after': b}
                def name(entry):
                    if isinstance(entry, str):
                        return entry
                    return entry.get('', entry.get('id', entry.get('Name'))) or json.dumps(entry, sort_keys=True)
                changes[f'{name(a)} -> {name(b)}'] += 1
    return {'changed': dict(changes), 'first_block': first}
