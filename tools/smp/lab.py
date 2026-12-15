#!/usr/bin/env python3
"""Run SMP tests with disposable worlds, private ports and real protocol-778 clients.

Set SMP_EULA_FILE to an existing accepted eula.txt, SMP_SERVER to a built
beichenmc and BEICHEN_DATA_DIR to the extracted 26.4 runtime. For lockstep,
stage the pinned launcher as .vanilla-26.4/server-26.4.jar. No player or
production endpoint is used. Each replay starts new processes and worlds.
"""
import argparse
import contextlib
import hashlib
import json
import os
import re
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
from save_diff import _rcon


def ports():
    with socket.socket() as game, socket.socket() as control:
        for sock in (game, control):
            sock.bind(('127.0.0.1', 0))
        return game.getsockname()[1], control.getsockname()[1]


def launch_command(vanilla, work):
    if vanilla:
        pin = tomllib.loads((ROOT / 'versions/26.4.toml').read_text(encoding='utf-8'))
        jar = ROOT / '.vanilla-26.4/server-26.4.jar'
        with jar.open('rb') as f:
            if hashlib.file_digest(f, 'sha1').hexdigest() != pin['server_jar_sha1']:
                raise ValueError('Vanilla bundle differs from versions/26.4.toml')
        return ['java', '-XX:ActiveProcessorCount=4', '-Xmx1536m', '-jar', str(jar), 'nogui']
    binary = Path(os.environ['SMP_SERVER']).resolve(strict=True)
    data = Path(os.environ.get('BEICHEN_DATA_DIR', ROOT / 'vanilla-data')).resolve(strict=True)
    if json.loads((data / 'meta.json').read_text(encoding='utf-8'))['id'] != '26.4':
        raise ValueError('expected 26.4 runtime data')
    # The vanilla-generate profile only enables the Overworld. Use the
    # complete survival system set with vanilla gameplay settings instead.
    shutil.copyfile(ROOT / 'profiles/vanilla.yml', work / 'beichenmc.yml')
    (work / 'server.toml').write_text('profile = "survival"\nrng_seed = 1\n[rcon]\nbind = "127.0.0.1"\n')
    return [str(binary), 'server.toml', '--data-dir', str(data)]


@contextlib.contextmanager
def server(out, password, vanilla=False, *, workdir=None, allow_flight=False, extra_env=None):
    name = 'vanilla' if vanilla else 'beichen'
    eula = Path(os.environ['SMP_EULA_FILE'])
    if 'eula=true' not in eula.read_text(encoding='utf-8').splitlines():
        raise ValueError('SMP_EULA_FILE must name an already accepted eula.txt')
    directory = contextlib.nullcontext(workdir) if workdir else tempfile.TemporaryDirectory(prefix=f'smp-{name}-')
    with directory as temp, (out / f'{name}.log').open('wb') as log:
        work = Path(temp)
        cmd = launch_command(vanilla, work)
        shutil.copyfile(eula, work / 'eula.txt')
        game, control = ports()
        (work / 'server.properties').write_text(
            f'server-ip=127.0.0.1\nserver-port={game}\nonline-mode=false\nenforce-secure-profile=false\n'
            f'enable-rcon=true\nrcon.port={control}\nrcon.password={password}\n'
            'level-name=world\nlevel-seed=1\nspawn-protection=0\nview-distance=5\nsimulation-distance=5\n'
            'white-list=false\ndifficulty=hard\npause-when-empty-seconds=-1\nmax-players=16\n'
            + ('allow-flight=true\n' if allow_flight else ''))
        proc = subprocess.Popen(cmd, cwd=work, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                                env={**os.environ, **extra_env} if extra_env else None)
        ready = False
        try:
            deadline = time.monotonic() + 180
            while time.monotonic() < deadline and proc.poll() is None:
                try:
                    if 'players' in _rcon(control, 'list', password):
                        ready = True
                        break
                except (ConnectionError, TimeoutError):
                    pass  # the listener is not up yet
                time.sleep(0.25)
            if not ready:
                raise RuntimeError(f'{name} did not start; see {log.name}')
            yield game, control
            if proc.poll() is not None:
                raise RuntimeError(f'{name} stopped during the test; see {log.name}')
        finally:
            if proc.poll() is None:
                if ready:
                    with contextlib.suppress(ConnectionError, TimeoutError):
                        _rcon(control, 'stop', password)
                else:
                    proc.terminate()
                try:
                    proc.wait(180)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise
        if proc.returncode:
            raise RuntimeError(f'{name} exited with {proc.returncode}; see {log.name}')


def report_probe(out, password):
    """File a real report after the ring has wrapped; verify the nine saved chunks."""
    import base64
    import zlib
    sys.path.insert(0, str(ROOT / 'tools/save_diff'))
    import anvil_dump

    os.environ['BEICHEN_BUG_REPORTS'] = '1'
    with tempfile.TemporaryDirectory(prefix='smp-bug-') as work:
        with server(out, password, workdir=work) as (game, control):
            def clock():
                return int(_rcon(control, 'time query gametime', password).split()[-2])

            start = clock()
            deadline = time.monotonic() + 90
            while clock() - start < 257:
                if time.monotonic() > deadline:
                    raise RuntimeError('server did not advance through the tick ring')
                time.sleep(0.5)
            note = 'check spawn blocks'
            smoke = subprocess.check_output(
                ['node', str(Path(__file__).with_name('bug_smoke.mjs')), '--port', str(game), '--note', note],
                text=True, env={**os.environ, 'BEICHEN_BUG_SMOKE': '1'}, timeout=70)
            capture = subprocess.check_output(
                [sys.executable, str(Path(__file__).with_name('bug_sidecar.py')), 'collect', '--once',
                 '--port', str(control), '--log', str(out / 'beichen.log'), '--world-dir', str(Path(work) / 'world')],
                text=True, env={**os.environ, 'BEICHEN_RCON_PASSWORD': password}, timeout=60)
            report = json.loads(capture)
            if (f"BUG_SMOKE_PASS id={report['id']} " not in smoke or report['note'] != note
                    or report['tick'] - report['tick_window']['from_tick'] != 200
                    or not report['logs']['line_count'] or report['dimension'] != 'minecraft:overworld'):
                raise RuntimeError('report identity, position or tick window did not match')
            x, _, z = report['pos']
            expected = {(x // 16 + dx, z // 16 + dz) for dx in (-1, 0, 1) for dz in (-1, 0, 1)}
            for record in report['chunk_snapshots']:
                raw = base64.b64decode(record['payload_b64'], validate=True)
                payload = raw[5:]
                if raw[4] != 3:
                    payload = zlib.decompress(payload, wbits=47)
                chunk = anvil_dump.read_named(payload)
                expected.remove((chunk['xPos'], chunk['zPos']))
            if expected:
                raise RuntimeError(f'missing chunks: {expected}')
            (out / 'report.json').write_text(capture, encoding='utf-8')
            print(f"report #{report['id']}: 9 decoded chunks, 200 ticks, {report['logs']['line_count']} log lines")
    return 0


def main():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest='mode', required=True)
    bug = sub.add_parser('report', help='verify a real /bug submission including terrain and tick logs')
    bug.add_argument('--out-dir', type=Path, required=True)
    pair = sub.add_parser('pair')
    pair.add_argument('--out-dir', type=Path, required=True)
    pair.add_argument('--seed')
    pair.add_argument('--ticks', type=int)
    pair.add_argument('scenario')
    soak = sub.add_parser('soak')
    soak.add_argument('--out-dir', type=Path, required=True)
    soak.add_argument('--bots', type=int, choices=range(5, 16), default=5)
    soak.add_argument('--seconds', type=int, default=5 * 24 * 3600)
    soak.add_argument('--seed', type=int, default=20261214)
    restart = sub.add_parser('restart', help='check tagged stacks and owner isolation across a cold restart')
    restart.add_argument('--out-dir', type=Path, required=True)
    restart.add_argument('--bots', type=int, choices=range(5, 16), default=5)
    engines = restart.add_mutually_exclusive_group()
    engines.add_argument('--vanilla', action='store_true', help='run the same control against Vanilla')
    engines.add_argument('--cross', action='store_true', help='Vanilla → BeichenMC → BeichenMC → Vanilla, same world')
    engines.add_argument('--export', action='store_true', help='create a new BeichenMC world and load it on Vanilla')
    args = p.parse_args()
    out = args.out_dir.resolve()
    out.mkdir(parents=True, exist_ok=True)
    password = secrets.token_hex(16)
    env = {**os.environ, 'SMP_RCON_PASSWORD': password, 'BEICHEN_BOT_PROTOCOL': '26.4'}
    if args.mode == 'report':
        return report_probe(out, password)
    if args.mode == 'restart':
        failed = False
        with tempfile.TemporaryDirectory(prefix='smp-restart-') as world:
            phases = [('seed', True), ('import', False), ('restart', False), ('reload', True)] if args.cross else [
                ('seed', args.vanilla), ('reload', args.vanilla)]
            if args.export:
                phases = [('seed', False), ('reload', True)]
            for phase, vanilla in phases:
                phase_dir = out / phase
                phase_dir.mkdir(exist_ok=True)
                with server(phase_dir, password, vanilla, workdir=world) as (game, control):
                    result = subprocess.call(['node', str(Path(__file__).with_name('conservation.mjs')), phase,
                                              str(game), str(control), str(args.bots), str(phase_dir / 'items.json')], env=env)
                    failed |= result != 0
                # A barrel can survive while thousands of surrounding blocks
                # become air. Inspect the complete log, including shutdown.
                with (phase_dir / ('vanilla.log' if vanilla else 'beichen.log')).open(errors='replace') as log:
                    issue = next((line for line in log if re.search(
                        r'\b(?:ERROR|FATAL)\b|quarantin|corrupt-chunk|WARN.*(?:failed to (?:save|load|read)|unknown block|discard|invalid chunk)',
                        line, re.I)), None)
                if issue:
                    print(f'{phase}: {issue[:300]}', file=sys.stderr)
                    failed = True
        return int(failed)
    with server(out, password, allow_flight=args.mode == 'pair') as (game, control):
        if args.mode == 'soak':
            print(f'Isolated bot lab ready: {args.bots} clients, seed {args.seed}, {args.seconds}s', flush=True)
            return subprocess.call(['node', str(Path(__file__).with_name('soak.mjs')), '--port', str(game),
                                    '--rcon-port', str(control), '--bots', str(args.bots), '--seconds', str(args.seconds),
                                    '--seed', str(args.seed), '--out', str(out / 'soak.json')], env=env)
        with server(out, password, vanilla=True, allow_flight=True) as (oracle_game, oracle_control):
            # Both processes and worlds belong to this invocation. Never use
            # a shared oracle lock or put the ephemeral password in a report.
            env['LOCKSTEP_LOCKED'] = '1'
            # Only disposable pairs are accelerated. Gameplay still advances
            # by the exact number of ticks requested at each checkpoint.
            env['SMP_PAIR_RATE'] = '100'
            command = ['node', str(ROOT / 'tools/lockstep/lockstep.js'), '--out-dir', str(out),
                       '--ours', f'127.0.0.1:{control}:env@{game}',
                       '--oracle', f'127.0.0.1:{oracle_control}:env@{oracle_game}']
            if args.seed is not None:
                command.extend(['--seed', args.seed])
            if args.ticks is not None:
                command.extend(['--ticks', str(args.ticks)])
            return subprocess.call([*command, args.scenario], env=env)


if __name__ == '__main__':
    sys.exit(main())
