"""Compare command execution with vanilla's real command implementations, per group.

derived from horizon-rust/horizon tools/test_command_exec_parity.py at afa7e36, MIT
Adapted: the oracle is `VanillaCommandExecOracle` (vanilla 26.3 `MinecraftServer`, generated overworld, the
player `Player` opped); the probe is `parity-probe command_exec` (`Server::run_command_detailed` on a booted test
server). Both run every `cmd` op of tools/parity/command_exec_corpus.py as the player and write one row per
recorded command: `cmd`, `messages` (the feedback lines the player receives) and `results` (the
`CommandResultCallback` pair). Rows must be equal, field by field.

Not compared yet, and so not in the pass count: the styled feedback (colour, bold... of each message), and
Horizon's mod fixtures (its raid, merchant, entity-physics probes). The world effects are read back through the
probe commands' own feedback, as in Horizon.

    python3 tools/parity/test_command_exec_parity.py                  # every group
    python3 tools/parity/test_command_exec_parity.py --only team      # the groups whose name contains "team"
"""
import argparse
from collections import Counter, defaultdict
import json
import re
import shutil
from pathlib import Path
import sys

try:
    from . import command_exec_corpus as corpus_module
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import command_exec_corpus as corpus_module
    import oracle_harness as oracle
    import pin

CLASS = 'VanillaCommandExecOracle'


def first_difference(vanilla, ours):
    """The kind of the first field that differs, and the text that names it (None when equal)."""
    if vanilla.get('results') != ours.get('results'):
        return 'results', f"oracle {vanilla.get('results')} probe {ours.get('results')}"
    left, right = vanilla.get('messages', []), ours.get('messages', [])
    if len(left) != len(right):
        return 'message count', f'oracle {len(left)} probe {len(right)}: oracle {left[:2]!r} probe {right[:2]!r}'
    for a, b in zip(left, right):
        if a != b:
            return 'message text', f'oracle {a!r} probe {b!r}'
    return None


def mask_artifacts(row):
    """Blank the values no setup can make equal: the probe's game time (its world ticks while it boots, the
    oracle's does not) and the wall-clock tick times of /tick query. Masked rows keep their messages' shape."""
    cmd = row.get('cmd', '')
    if cmd.startswith('/time query gametime'):
        rules = [(r'\d+', 'N')]
        results = [[ok, 'N'] for ok, _ in row.get('results', [])]
    elif cmd.startswith('/tick query'):
        rules = [(r'\d+(\.\d+)?ms', 'Nms')]
        results = row.get('results', [])
    else:
        return row
    messages = row.get('messages', [])
    for pattern, repl in rules:
        messages = [re.sub(pattern, repl, text) for text in messages]
    return {**row, 'messages': messages, 'results': results}


def class_key(kind, detail):
    """Group mismatches by their shape: numbers and quoted names are masked."""
    shape = re.sub(r'\d+(\.\d+)?', 'N', detail)
    shape = re.sub(r'"[^"]*"', '"S"', shape)
    return kind, shape[:160]


def write_script(path, groups):
    """One JSON line per op; returns the group name of each recorded command, in order."""
    owners = []
    lines = []
    for name, ops in groups:
        for op in ops:
            lines.append(json.dumps(op))
            if op['op'] == 'cmd' and op.get('record', True):
                owners.append(name)
    path.write_text('\n'.join(lines) + '\n', encoding='utf-8')
    return owners


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--only', help='run only groups whose name contains this')
    parser.add_argument('--build', type=Path, help='work directory (default: the release cache, command-exec/)')
    parser.add_argument('--seed', type=int, default=1, help='world seed for the oracle')
    parser.add_argument('--limit', type=int, default=25, help='print at most this many mismatching commands')
    parser.add_argument('--top', type=int, default=15, help='print at most this many mismatch classes')
    parser.add_argument('--allow-gaps', action='store_true', help='report mismatches without failing')
    parser.add_argument('--reuse', action='store_true', help='compare the outputs already in --build')
    args = parser.parse_args()

    release = pin.target()
    build = (args.build or oracle.CACHE / release / 'command-exec').resolve()
    build.mkdir(parents=True, exist_ok=True)
    groups = [(name, ops) for name, ops in corpus_module.groups() if not args.only or args.only in name]
    if not groups:
        raise SystemExit(f'no group matches {args.only!r}')
    script, oracle_out, probe_out = build / 'script.jsonl', build / 'oracle.jsonl', build / 'probe.jsonl'
    owners = write_script(script, groups)

    if not args.reuse:
        oracle.compile_oracle(release, [CLASS])
        shutil.rmtree(build / 'universe', ignore_errors=True)
        oracle.java_run(release, CLASS, [build / 'universe', script, oracle_out, args.seed], build, 'oracle')
        binary = oracle.build_probe()
        oracle.probe_run(binary, ['command_exec', script, probe_out], build, 'probe')

    left = [json.loads(line) for line in oracle_out.read_text(encoding='utf-8').splitlines() if line.strip()]
    right = [json.loads(line) for line in probe_out.read_text(encoding='utf-8').splitlines() if line.strip()]
    if not (len(left) == len(right) == len(owners)):
        raise SystemExit(f'record count: script {len(owners)}, oracle {len(left)}, probe {len(right)}')

    total, matched = Counter(), Counter()
    classes = defaultdict(list)
    for index, (name, a, b) in enumerate(zip(owners, left, right)):
        total[name] += 1
        if a.get('cmd') != b.get('cmd'):
            raise SystemExit(f'record {index} is for {a.get("cmd")!r} on one side and {b.get("cmd")!r} on the other')
        difference = first_difference(mask_artifacts(a), mask_artifacts(b))
        if difference is None:
            matched[name] += 1
            continue
        kind, detail = difference
        classes[class_key(kind, detail)].append((name, a['cmd'], detail))

    print(f'{release}: {CLASS} / parity-probe command_exec, {len(owners)} recorded commands')
    for name, _ in groups:
        if total[name]:
            print(f'  {name:<24} {matched[name]:>4}/{total[name]:<4}')
    mismatches = sum(len(rows) for rows in classes.values())
    print(f'{sum(matched.values())}/{len(owners)} commands match ({mismatches} mismatches, '
          f'{len(classes)} classes)')
    for (kind, shape), rows in sorted(classes.items(), key=lambda item: -len(item[1]))[:args.top]:
        group, command, detail = rows[0]
        print(f'\n{len(rows):>4}  {kind}: {shape}\n      e.g. [{group}] {command}\n           {detail[:220]}')
    for name, command, detail in [row for rows in classes.values() for row in rows][:args.limit]:
        print(f'  [{name}] {command}: {detail[:200]}')
    (build / 'report.json').write_text(json.dumps({
        'schema': 1, 'release': release, 'groups': {name: [matched[name], total[name]] for name, _ in groups},
        'mismatches': mismatches,
    }, indent=1), encoding='utf-8')
    return 1 if mismatches and not args.allow_gaps else 0


if __name__ == '__main__':
    sys.exit(main())
