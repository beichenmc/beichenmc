#!/usr/bin/env python3
"""Compare beichen's command parser with vanilla's real Brigadier command tree, command by command.

derived from horizon-rust/horizon tools/test_command_parse_parity.py at afa7e36, MIT

VanillaCommandParseOracle (tools/parity/java) builds vanilla's `Commands` dispatcher on the pinned
release, exports the whole tree, and parses the corpus (tools/parity/command_parse_corpus.py) at each
permission level. `parity-probe command_parse` runs beichen's `Dispatcher::parse` and `command::suggest`
over the same lines on a booted test server. For every input the parse success, the exact error text and
cursor, and the completion suggestions at the end of the input must match; node names are not compared
(they are internal to each implementation).

    tools/parity/test_command_parse_parity.py                 # all permissions (4, 2, 0)
    tools/parity/test_command_parse_parity.py --permission 4  # one level

Output: a per-command table (command root -> matching/total inputs), the top mismatch classes, and the
first mismatches per class. `mismatches.jsonl` and `report.json` keep every difference in the run directory.
Exit status is 1 when any input differs, unless --allow-gaps.
"""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import platform
import sys

try:
    from . import command_parse_corpus as corpus_module
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import command_parse_corpus as corpus_module
    import oracle_harness as oracle
    import pin

ORACLE = 'VanillaCommandParseOracle'


def root_of(line):
    """The command root an input belongs to: its first token without the leading slash."""
    token = line.lstrip('/').split(' ', 1)[0]
    return token or '<empty>'


def classify(vanilla, ours):
    """The first difference between one vanilla row and ours, as a mismatch class (None when they agree)."""
    if vanilla['parse'].get('ok') != ours['parse'].get('ok'):
        return 'parse success differs'
    if not vanilla['parse'].get('ok'):
        if vanilla['parse'].get('error') != ours['parse'].get('error'):
            return 'error text differs'
        if vanilla['parse'].get('cursor') != ours['parse'].get('cursor'):
            return 'error cursor differs'
    if vanilla['sugg'] != ours['sugg']:
        if vanilla['sugg'].get('list') != ours['sugg'].get('list'):
            return 'suggestion list differs'
        return 'suggestion range differs'
    return None


def compare(vanilla_path, ours_path, limit):
    """Return (per-root totals, per-class counts, mismatch rows, skipped crash rows)."""
    vanilla = [json.loads(line) for line in vanilla_path.open(encoding='utf-8')]
    ours = [json.loads(line) for line in ours_path.open(encoding='utf-8')]
    if len(vanilla) != len(ours):
        sys.exit(f'line count differs: vanilla {len(vanilla)} ours {len(ours)}')
    totals = defaultdict(lambda: [0, 0])
    classes = Counter()
    rows = []
    skipped = 0
    for v, o in zip(vanilla, ours):
        if v['in'] != o['in']:
            sys.exit(f'input order differs: {v["in"]!r} vs {o["in"]!r}')
        if 'crash' in v:
            skipped += 1
            continue
        kind = classify(v, o)
        root = root_of(v['in'])
        totals[root][1] += 1
        if kind is None:
            totals[root][0] += 1
            continue
        classes[kind] += 1
        rows.append({'class': kind, 'in': v['in'], 'vanilla': v, 'ours': o})
    (vanilla_path.with_name('mismatches.jsonl')).write_text(
        ''.join(json.dumps(row, ensure_ascii=False) + '\n' for row in rows), encoding='utf-8')
    return totals, classes, rows, skipped


def show(rows, limit):
    """The first `limit` mismatches of each class (every class when limit is 0)."""
    shown = Counter()
    for row in rows:
        if limit and shown[row['class']] >= limit:
            continue
        shown[row['class']] += 1
        v, o = row['vanilla'], row['ours']
        print(row['class'], repr(row['in']))
        print('  vanilla', json.dumps(v.get('parse'), ensure_ascii=False)[:240], json.dumps(v.get('sugg'), ensure_ascii=False)[:240])
        print('  ours   ', json.dumps(o.get('parse'), ensure_ascii=False)[:240], json.dumps(o.get('sugg'), ensure_ascii=False)[:240])


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--permission', type=int, nargs='*', default=[4, 2, 0])
    parser.add_argument('--limit', type=int, default=5, help='print at most this many mismatches per class (0 = all)')
    parser.add_argument('--allow-gaps', action='store_true', help='report mismatches without failing')
    parser.add_argument('--work-dir', type=Path, help='run directory (default .local/parity/<release>/command-parse)')
    args = parser.parse_args()

    release = pin.target()
    build = (args.work_dir or oracle.CACHE / release / 'command-parse').resolve()
    build.mkdir(parents=True, exist_ok=True)
    report_path = build / 'report.json'
    report_path.unlink(missing_ok=True)

    oracle.compile_oracle(release, names=(ORACLE,))
    oracle.java_run(release, ORACLE, ['registries', build], build, 'java-registries')
    oracle.java_run(release, ORACLE, ['tree', build], build, 'java-tree')
    tree = json.loads((build / 'tree.json').read_text(encoding='utf-8'))
    registries = json.loads((build / 'registries.json').read_text(encoding='utf-8'))
    corpus = corpus_module.corpus(tree, registries)
    corpus_path = build / 'corpus.txt'
    corpus_path.write_text(''.join(line + '\n' for line in corpus), encoding='utf-8')

    binary = oracle.build_probe()
    summary = []
    all_rows = []
    all_totals = defaultdict(lambda: [0, 0])
    all_classes = Counter()
    for permission in args.permission:
        level = build / f'perm{permission}'
        level.mkdir(exist_ok=True)
        stamp = level / 'vanilla.stamp'
        digest = hashlib.sha256(corpus_path.read_bytes() + Path(oracle.JAVA_ROOT / 'dev' / 'beichen' / 'parity' / f'{ORACLE}.java').read_bytes()).hexdigest()
        if not (stamp.exists() and stamp.read_text() == digest and (level / 'vanilla.jsonl').exists()):
            oracle.java_run(release, ORACLE, ['run', level, corpus_path, permission], level, f'java-run-perm{permission}')
            stamp.write_text(digest)
        oracle.probe_run(binary, ['command_parse', corpus_path, permission, level / 'rust.jsonl'], level, f'rust-perm{permission}')
        totals, classes, rows, skipped = compare(level / 'vanilla.jsonl', level / 'rust.jsonl', args.limit)
        count = sum(total for _, total in totals.values())
        matched = sum(ok for ok, _ in totals.values())
        print(f'permission {permission}: {matched}/{count} commands match ({skipped} oracle crashes skipped)', flush=True)
        summary.append({'permission': permission, 'commands': count, 'matches': matched, 'skipped': skipped,
                        'classes': dict(classes)})
        for root, (ok, total) in totals.items():
            all_totals[root][0] += ok
            all_totals[root][1] += total
        all_classes.update(classes)
        all_rows.extend({**row, 'permission': permission} for row in rows)

    print('\nper command (matching/total, every permission):')
    for root, (ok, total) in sorted(all_totals.items(), key=lambda item: (item[1][0] - item[1][1], item[0])):
        print(f'  {root:<24} {ok}/{total}')
    print('\nmismatch classes (all permissions):')
    for kind, count in all_classes.most_common():
        print(f'  {count:6d}  {kind}')
    print()
    show(all_rows, args.limit)

    total_failures = sum(all_classes.values())
    total = sum(total for _, total in all_totals.values())
    report = {'schema': 1, 'release': release, 'platform': platform.platform(), 'results': summary,
              'per_command': {root: {'matches': ok, 'total': count} for root, (ok, count) in all_totals.items()},
              'scope': 'Parse success, error text and cursor, and end-of-input suggestions of a tree-walked corpus; '
                       'node names are not compared.'}
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding='utf-8')
    print(f'\n{total - total_failures}/{total} commands match across {len(args.permission)} permission level(s); report: {report_path}')
    if total_failures and not args.allow_gaps:
        sys.exit(1)


if __name__ == '__main__':
    main()
