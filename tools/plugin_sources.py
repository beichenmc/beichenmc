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
                and all(re.fullmatch(SHA, pin[key]) for key in ('commit', 'tree'))
                and ('bundled_from' not in pin or re.fullmatch(SHA, pin['bundled_from'])),
                f'Invalid pin: {name}')
    return pins


def trees(revision, paths):
    return {line.split('\t')[1]: line.split()[2]
            for line in git('ls-tree', revision, '--', *paths).splitlines()}


def check(pins):
    paths = ['plugins/' + name for name in pins]
    dirty = git('status', '--porcelain', '--ignored', '--', *paths)
    require(not dirty, f'Local plugin changes; commit or set aside first:\n{dirty}')
    current = trees('HEAD', paths)
    sources = {}
    for rev in sorted({p['bundled_from'] for p in pins.values() if 'bundled_from' in p}):
        ancestry = subprocess.run(['git', 'merge-base', '--is-ancestor', rev, 'HEAD'], cwd=ROOT)
        require(ancestry.returncode == 0, f'Bundled source {rev} missing from ancestry; verify with full history')
        # The integration commit retains the exact standalone origin in its own lock.
        sources[rev] = trees(rev, paths), json.loads(git('show', rev + ':tools/plugin-sources.json'))
    for name, pin in pins.items():
        path = 'plugins/' + name
        expected = pin['tree']
        if 'bundled_from' in pin:
            snapshot, origins = sources[pin['bundled_from']]
            require(origins.get(name) == {k: pin[k] for k in ('repo', 'commit', 'tree')},
                    f'{name}: standalone origin differs from integration history')
            expected = snapshot.get(path)
        require(expected and current.get(path) == expected, f'{name}: snapshot differs from lock')
    print(f'Verified {len(pins)} bundled packages')


def update(pins, name, commit, replace_integrated):
    require(re.fullmatch(SHA, commit), 'Provide a full lowercase commit SHA')
    repo = pins[name]['repo']
    group = {n: p for n, p in pins.items() if p['repo'] == repo}
    check(group)
    require(replace_integrated or not any('bundled_from' in p for p in group.values()),
            'Review host changes first. Use --replace-integrated to replace them with standalone sources.')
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
        pin.pop('bundled_from', None)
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
    refresh.add_argument('--replace-integrated', action='store_true',
                         help='Replace reviewed server-side plugin changes with upstream source')
    args = cli.parse_args()
    if args.command == 'verify':
        check(pins)
    else:
        update(pins, args.package, args.commit, args.replace_integrated)
