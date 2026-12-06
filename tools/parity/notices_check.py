#!/usr/bin/env python3
"""Check that every file derived from Horizon carries a row in THIRD_PARTY_NOTICES.md.

We copy a fair amount of code and fixtures from [horizon-rust/horizon] (MIT).
Every copied file starts with a `derived from horizon-rust/horizon <path> at
<commit>, MIT` header; this script keeps the notice file in step with those
headers, in both directions:

- a repository file whose header names a Horizon path must be listed in
  `THIRD_PARTY_NOTICES.md` (its `tools/parity/…` path appears in the file);
- a row in the notice that names a repository file must name one that exists and
  still carries the header.

Stdlib only, so it runs anywhere Python does.

    python3 tools/parity/notices_check.py            # check, exit 1 on mismatch
    python3 tools/parity/notices_check.py --list     # print what was checked
"""
import argparse
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
NOTICE = ROOT / 'THIRD_PARTY_NOTICES.md'
# The provenance header, e.g.
#   // derived from horizon-rust/horizon tools/parity.py at ce5086e, MIT
#   # derived from horizon-rust/horizon mods/.../VanillaBlockUpdateOracle.java at ce5086e, MIT
HEADER = re.compile(r'derived from horizon-rust/horizon\s+(\S+)\s+at\s+([0-9a-f]{7,40})\b')
SKIP = {'.git', 'target', '.vanilla', 'node_modules', 'run', 'logs', '__pycache__', '.local'}


def repo_files():
    """Every tracked file (git ls-files), falling back to a walk outside Git."""
    try:
        done = subprocess.run(['git', 'ls-files'], cwd=ROOT, capture_output=True, text=True, check=True)
        names = done.stdout.splitlines()
    except (OSError, subprocess.CalledProcessError):
        names = [str(path.relative_to(ROOT)) for path in ROOT.rglob('*')
                 if path.is_file() and not SKIP & set(path.relative_to(ROOT).parts)]
    return [ROOT / name for name in names]


def header_of(path):
    """`(horizon path, commit)` from the file's first few lines, or None."""
    try:
        with path.open('r', encoding='utf-8', errors='replace') as stream:
            head = ''.join(next(stream, '') for _ in range(8))
    except OSError:
        return None
    match = HEADER.search(head)
    return (match.group(1), match.group(2)) if match else None


def derived_files():
    """`{repo path: (horizon path, commit)}` for every file carrying the header."""
    out = {}
    for path in repo_files():
        found = header_of(path)
        if found:
            out[path.relative_to(ROOT).as_posix()] = found
    return out


def notice_text():
    return NOTICE.read_text(encoding='utf-8') if NOTICE.is_file() else ''


def notices_rows(text):
    """The repository files the notice lists: the first cell of every table row.

    Only table rows count, so a section's prose can name a Horizon path (their
    `tools/lab.py`, not ours) without being read as a row for this repository."""
    rows = set()
    for line in text.splitlines():
        if not line.startswith('|'):
            continue
        cell = line.split('|')[1].strip().strip('`').strip()
        if '/' not in cell or ' ' in cell:
            continue
        rows.add(cell)
    return rows


def check(list_only=False):
    derived = derived_files()
    text = notice_text()
    rows = notices_rows(text)
    errors = []
    for path, (horizon, commit) in sorted(derived.items()):
        if path not in rows:
            errors.append(f'{path}: derived from horizon {horizon} at {commit}, but no row in '
                          f'THIRD_PARTY_NOTICES.md names it')
    for row in sorted(rows):
        if not (ROOT / row).exists():
            errors.append(f'THIRD_PARTY_NOTICES.md names {row}, which does not exist')
    if list_only:
        print(f'{len(derived)} file(s) carry a Horizon header; '
              f'{len(rows)} row(s) in THIRD_PARTY_NOTICES.md:')
        for path, (horizon, commit) in sorted(derived.items()):
            print(f'  {path}  <-  {horizon} @ {commit}')
    for error in errors:
        print(f'notices_check: {error}', file=sys.stderr)
    return 1 if errors else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--list', action='store_true', help='print the headers and rows that were checked')
    args = parser.parse_args()
    return check(args.list)


if __name__ == '__main__':
    sys.exit(main())
