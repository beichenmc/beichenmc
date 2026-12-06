#!/usr/bin/env python3
# derived from horizon-rust/horizon tools/anvil_dump.py at ce5086e, MIT
"""Dump Minecraft NBT files (level.dat, data/*.dat, players/*.dat) and Anvil
region chunks (region/, entities/, poi/) as readable SNBT-like text.

  anvil_dump.py FILE.dat [PATH...]
  anvil_dump.py r.0.0.mca [CX CZ] [PATH...]

PATH selects nested keys (for example `sections 3 block_states`). Long
arrays are summarised unless --full is given; --typed suffixes numbers
with their NBT type (b, s, l, f, d; plain ints are TAG_Int).

Ported from Horizon's tools/anvil_dump.py (MIT); see THIRD_PARTY_NOTICES.md and
tools/save_diff.py, which uses it for a vanilla -> us -> vanilla save
round-trip. The additions are the batch helpers at the bottom
(`load_region_all`, `iter_dat_files`, `flatten`, `canonical`, `dump_value`) and
`--json`.

  anvil_dump.py r.0.0.mca --json          # { "cx,cz": chunk } for every chunk
  anvil_dump.py --world DIR --json        # the whole world, one object
"""
import gzip
import io
import json
import os
import struct
import sys
import zlib


def read_tag(f, tag_id):
    if tag_id == 1:
        return ('b', struct.unpack('>b', f.read(1))[0])
    if tag_id == 2:
        return ('s', struct.unpack('>h', f.read(2))[0])
    if tag_id == 3:
        return struct.unpack('>i', f.read(4))[0]
    if tag_id == 4:
        return ('l', struct.unpack('>q', f.read(8))[0])
    if tag_id == 5:
        return ('f', struct.unpack('>f', f.read(4))[0])
    if tag_id == 6:
        return ('d', struct.unpack('>d', f.read(8))[0])
    if tag_id == 7:
        n = struct.unpack('>i', f.read(4))[0]
        return ('B', list(struct.unpack(f'>{n}b', f.read(n))))
    if tag_id == 8:
        n = struct.unpack('>H', f.read(2))[0]
        return f.read(n).decode('utf-8', 'replace')
    if tag_id == 9:
        inner, n = struct.unpack('>bi', f.read(5))
        return [read_tag(f, inner) for _ in range(max(n, 0))]
    if tag_id == 10:
        out = {}
        while True:
            t = f.read(1)[0]
            if t == 0:
                return out
            n = struct.unpack('>H', f.read(2))[0]
            name = f.read(n).decode('utf-8', 'replace')
            out[name] = read_tag(f, t)
    if tag_id == 11:
        n = struct.unpack('>i', f.read(4))[0]
        return ('I', list(struct.unpack(f'>{n}i', f.read(4 * n))))
    if tag_id == 12:
        n = struct.unpack('>i', f.read(4))[0]
        return ('L', list(struct.unpack(f'>{n}q', f.read(8 * n))))
    raise ValueError(f'bad tag id {tag_id}')


def read_named(data):
    f = io.BytesIO(data)
    t = f.read(1)[0]
    n = struct.unpack('>H', f.read(2))[0]
    f.read(n)
    return read_tag(f, t)


def read_dat(path):
    raw = open(path, 'rb').read()
    if raw[:2] == b'\x1f\x8b':
        raw = gzip.decompress(raw)
    return read_named(raw)


def region_chunks(path):
    data = open(path, 'rb').read()
    out = {}
    for i in range(1024):
        off = int.from_bytes(data[i * 4:i * 4 + 3], 'big')
        if off == 0:
            continue
        start = off * 4096
        length = struct.unpack('>i', data[start:start + 4])[0]
        codec = data[start + 4] & 0x7F
        payload = data[start + 5:start + 4 + length]
        if codec == 1:
            payload = gzip.decompress(payload)
        elif codec == 2:
            payload = zlib.decompress(payload)
        out[(i & 31, i >> 5)] = read_named(payload)
    return out


def plain(v, full, typed=False):
    if isinstance(v, tuple):
        kind, val = v
        if kind in 'bsldf':
            return f'{val}{kind}' if typed else val
        if not full and len(val) > 8:
            return f'{kind}[{len(val)}: {val[:4]}...]'
        return val
    if isinstance(v, dict):
        return {k: plain(x, full, typed) for k, x in v.items()}
    if isinstance(v, list):
        return [plain(x, full, typed) for x in v]
    return v


def select(v, path):
    for p in path:
        if isinstance(v, list):
            v = v[int(p)]
        elif isinstance(v, tuple):
            v = v[1][int(p)]
        else:
            v = v[p]
    return v


def main(argv):
    full = '--full' in argv
    typed = '--typed' in argv
    as_json = '--json' in argv
    world = None
    jsonl_out = None
    if '--world' in argv:
        i = argv.index('--world')
        world = argv[i + 1]
        argv = argv[:i] + argv[i + 2:]
    if '--world-jsonl' in argv:
        i = argv.index('--world-jsonl')
        jsonl_out = (argv[i + 1], argv[i + 2])
        argv = argv[:i] + argv[i + 3:]
    argv = [a for a in argv if a not in ('--full', '--typed', '--json')]
    if jsonl_out is not None:
        # Whole-world streaming mode: one JSON record per line, keyed by
        # (relative path, index), for a merge join in `save_diff.py`.
        root, out = jsonl_out
        n = dump_world_jsonl(root, out)
        print(f'{n} records -> {out}')
        return 0
    if world is not None:
        # Whole-world batch mode: { relpath -> { path -> value } }.
        out = dump_world(world, full, typed)
        print(json.dumps(out, indent=1, default=str))
        return 0
    if not argv:
        print(__doc__)
        return 1
    path = argv[0]
    rest = argv[1:]
    if path.endswith('.mca'):
        chunks = load_region_all(path) if as_json else region_chunks(path)
        if len(rest) >= 2 and rest[0].lstrip('-').isdigit():
            cx, cz = int(rest[0]) & 31, int(rest[1]) & 31
            value = chunks[(cx, cz)]
            rest = rest[2:]
        else:
            if as_json:
                print(json.dumps({f'{cx},{cz}': dump_value(v, full, typed)
                                  for (cx, cz), v in chunks.items()},
                                 indent=1, default=str))
            else:
                print(json.dumps(sorted(chunks)))
            return 0
    else:
        value = read_dat(path)
    print(json.dumps(plain(select(value, rest), full, typed), indent=1))
    return 0


def dump_world(root, full=False, typed=False):
    """{ relative path -> { flattened path -> value } } for a whole world dir.

    Covers every `.dat` (level.dat, data/, players/, dimensions/, advancements/)
    and every Anvil region file under region/entities/poi, so a save round trip
    can be compared file by file.
    """
    import os
    out = {}
    for full_path, rel in iter_dat_files(root):
        try:
            value = read_dat(full_path)
        except Exception as exc:  # a corrupt file is itself a finding
            out[rel] = {'__error__': str(exc)}
            continue
        out[rel] = {k: canonical(k, v) for k, v in flatten(value).items()}
    for dirpath, _dirs, files in os.walk(root):
        for f in files:
            if not f.endswith('.mca'):
                continue
            full_path = os.path.join(dirpath, f)
            rel = os.path.relpath(full_path, root)
            try:
                chunks = load_region_all(full_path)
            except Exception as exc:
                out[rel] = {'__error__': str(exc)}
                continue
            for (cx, cz), chunk in chunks.items():
                out[f'{rel}#{cx},{cz}'] = {
                    k: canonical(k, v) for k, v in flatten(chunk).items()
                }
    return out


# ---------------------------------------------------------------------------
# Batch helpers (not in the original Horizon script)
# ---------------------------------------------------------------------------

def region_origin(path):
    """`(rx, rz)` from `r.<rx>.<rz>.mca`, else `(0, 0)` for an unnamed file."""
    import re
    m = re.search(r'r\.(-?\d+)\.(-?\d+)\.mca$', os.path.basename(path))
    return (int(m.group(1)), int(m.group(2))) if m else (0, 0)


def iter_region_chunks(path):
    """`(index, (cx, cz), chunk)` for each stored chunk, in header-index order.

    Decodes ONE chunk at a time. Holding a whole world dumped as Python
    objects costs gigabytes (a rich 68 MB world is ~11k chunks whose
    `sections` lists alone are hundreds of MB), so the comparison walks the
    world record by record instead.
    """
    rx, rz = region_origin(path)
    data = open(path, 'rb').read()
    for i in range(1024):
        off = int.from_bytes(data[i * 4:i * 4 + 3], 'big')
        if off == 0:
            continue
        start = off * 4096
        length = struct.unpack('>i', data[start:start + 4])[0]
        codec = data[start + 4] & 0x7F
        payload = data[start + 5:start + 4 + length]
        if codec == 1:
            payload = gzip.decompress(payload)
        elif codec == 2:
            payload = zlib.decompress(payload)
        yield i, (rx * 32 + (i & 31), rz * 32 + (i >> 5)), read_named(payload)


def load_region_all(path):
    """`{ (cx, cz) -> chunk }` for one .mca, WITHOUT masking the coords to 0..31.

    `region_chunks` keys by the in-region index, which is all its CLI needs;
    a whole-world diff must keep the real chunk coordinates so two dumps of
    the same world line up. Prefer `iter_region_chunks` on a big world.
    """
    return {pos: chunk for _i, pos, chunk in iter_region_chunks(path)}


def iter_dat_files(root):
    """Every `.dat` under `root`, as `(full path, relative path)`, sorted."""
    out = []
    for dirpath, _dirs, files in os.walk(root):
        for f in files:
            if f.endswith('.dat'):
                full = os.path.join(dirpath, f)
                out.append((full, os.path.relpath(full, root)))
    out.sort(key=lambda p: p[1])
    return out


def iter_region_files(root):
    """Every `.mca` under `root`, as `(full path, relative path)`, sorted."""
    out = []
    for dirpath, _dirs, files in os.walk(root):
        for f in files:
            if f.endswith('.mca'):
                full = os.path.join(dirpath, f)
                out.append((full, os.path.relpath(full, root)))
    out.sort(key=lambda p: p[1])
    return out


def iter_world_records(root):
    """Yield one `(key, record)` per stored object of a world, in a total order.

    `key` is `(relpath, index)` — `-1` for a `.dat` file, the region header
    index for a chunk — so two dumps of the same world merge-join without
    loading either: a rich world is ~11k chunks whose `sections` alone run to
    hundreds of megabytes, so keeping two full copies in RAM is avoided.

    The order must be TOTAL and identical on both sides (that is what the
    merge join relies on), so every `.dat` and `.mca` is listed together and
    sorted by relative path; a region expands to its header slots in
    ascending index order, which is a pure function of the chunk coordinate
    (`(cx & 31) + (cz & 31) * 32`, `RegionFile.getOffset`).

    `record` is `{"file": rel, "pos": [cx, cz] | None, "values": {path: leaf}}`.
    """
    files = [(rel, full, 'dat') for full, rel in iter_dat_files(root)]
    files += [(rel, full, 'mca') for full, rel in iter_region_files(root)]
    files.sort(key=lambda f: (f[0], f[2]))
    for rel, full, kind in files:
        if kind == 'dat':
            try:
                value = read_dat(full)
            except Exception as exc:  # a corrupt file is itself a finding
                yield (rel, -1), {'file': rel, 'pos': None, 'error': str(exc)}
                continue
            yield (rel, -1), {'file': rel, 'pos': None,
                              'values': {k: canonical(k, v) for k, v in flatten(value).items()}}
            continue
        try:
            for i, pos, chunk in iter_region_chunks(full):
                yield (rel, i), {'file': rel, 'pos': list(pos),
                                 'values': {k: canonical(k, v) for k, v in flatten(chunk).items()}}
        except Exception as exc:
            yield (rel, 0), {'file': rel, 'pos': None,
                             'error': str(exc), 'partial': True}


def dump_world_jsonl(root, out_path):
    """Write `iter_world_records` to `out_path`, one JSON object per line.

    Line 1 is a header. Records are keyed and ordered, so `save_diff.py`
    merge-joins two dumps of different worlds without holding them.
    """
    n = 0
    with open(out_path, 'w') as fh:
        fh.write(json.dumps({'__dump__': 1, 'root': str(root)}) + '\n')
        for key, rec in iter_world_records(root):
            rec['key'] = list(key)
            fh.write(json.dumps(rec, default=str) + '\n')
            n += 1
    return n


def flatten(value, prefix=''):
    """{ path -> leaf } for one NBT value. Lists and long arrays are kept whole
    (they are compared as values, not element by element: a reordered
    `sections` list is not a save bug, an extra section is)."""
    out = {}
    if isinstance(value, dict):
        for k, v in value.items():
            out.update(flatten(v, f'{prefix}/{k}' if prefix else k))
    else:
        out[prefix] = value
    return out


def canonical(key, value):
    """Strip what a save round-trip is allowed to change on its own.

    * `DataVersion` — the writer's, not the content's.
    * `LastUpdate` / `last_played` / `Time`-like wall clocks.
    * `SizeOnDisk`, `UUID` of a chunk section container, `LastModified`.
    * float noise: the reader returns ('f', x) / ('d', x) pairs; two writers
      that agree to 1e-6 are the same number.

    Kept conservative on purpose: anything not listed is a real divergence and
    must be reported.
    """
    VOLATILE = {
        'DataVersion', 'LastUpdate', 'last_played', 'LastModified',
        'SizeOnDisk', 'LastSeen', 'thunderTime', 'rainTime',
    }
    leaf = key.rsplit('/', 1)[-1]
    if leaf in VOLATILE:
        return None
    if isinstance(value, tuple) and len(value) == 2 and value[0] in ('f', 'd'):
        return round(float(value[1]), 6)
    if isinstance(value, tuple) and len(value) == 2 and value[0] in ('b', 's', 'l'):
        return value[1]
    if isinstance(value, list):
        return [canonical('', v) for v in value]
    return value


def dump_value(value, full=False, typed=False):
    """The JSON-able form `plain()` would print, returned instead."""
    return plain(value, full, typed)


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
