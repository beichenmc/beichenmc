#!/usr/bin/env python3
"""Check bundled Blood packages offline, or refresh one repo at an exact commit."""

import argparse
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / 'tools/plugin-sources.json'
OWNER = 'beichenmc'
REPO = r'beichen-[a-z0-9-]+'
SHA = r'[0-9a-f]{40}'


def git(*args):
    return subprocess.check_output(['git', *args], cwd=ROOT, text=True).strip()


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def load():
    pins = json.loads(LOCK.read_text())
    packages = {p.parent.name for p in (ROOT / 'plugins').glob('*/package.blood')}
    require(set(pins) == packages - {'xb_demo_hot', 'xb_demo_static', 'xb_mod_example'},
            'Plugin lock and bundled packages disagree')
    for name, pin in pins.items():
        require(re.fullmatch(r'xb_[a-z0-9_]+', name) and re.fullmatch(REPO, pin['repo'])
                and all(re.fullmatch(SHA, pin[key]) for key in ('commit', 'tree')),
                f'Invalid pin: {name}')
    return pins


def check(pins):
    paths = ['plugins/' + name for name in pins]
    dirty = git('status', '--porcelain', '--ignored', '--', *paths)
    require(not dirty, f'Local plugin changes; commit or set aside first:\n{dirty}')
    trees = {line.split('\t')[1]: line.split()[2] for line in git('ls-tree', 'HEAD', '--', *paths).splitlines()}
    for name, pin in pins.items():
        require(trees.get('plugins/' + name) == pin['tree'], f'{name}: snapshot differs from lock')
    print(f'Verified {len(pins)} bundled packages')


def update(pins, name, commit):
    require(re.fullmatch(SHA, commit), 'Provide a full lowercase commit SHA')
    repo = pins[name]['repo']
    group = {n: p for n, p in pins.items() if p['repo'] == repo}
    check(group)
    git('fetch', '--no-tags', f'https://github.com/{OWNER}/{repo}.git', commit)
    require(git('rev-parse', 'FETCH_HEAD^{commit}') == commit, 'Unexpected fetched commit')
    paths = []
    for package, pin in group.items():
        path = 'plugins/' + package
        tree = git('rev-parse', f'{commit}:{path}')
        files = git('ls-tree', tree).splitlines()
        require(all(re.fullmatch(r'100644 blob [0-9a-f]{40}\t[\w.-]+\.blood', f) for f in files),
                f'{package}: expected only regular Blood source files')
        manifest = git('show', f'{tree}:package.blood')
        require(re.search(rf'^\s*name:\s*"{package}"\s*$', manifest, re.M), 'Wrong package name')
        paths.append(path)
        pin.update(commit=commit, tree=tree)
    git('restore', '--source=' + commit, '--worktree', '--', *paths)
    LOCK.write_text(json.dumps(pins, indent=2, sort_keys=True) + '\n')
    print('Review and test before committing:', *paths, LOCK.relative_to(ROOT))


if __name__ == '__main__':
    pins = load()
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(dest='command', required=True)
    commands.add_parser('verify')
    refresh = commands.add_parser('update')
    refresh.add_argument('package', choices=sorted(pins))
    refresh.add_argument('commit')
    args = cli.parse_args()
    if args.command == 'verify':
        check(pins)
    else:
        update(pins, args.package, args.commit)
