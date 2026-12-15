#!/usr/bin/env python3
"""Deterministic tests for the unified runner (tools/parity/runner.py).

Runnable directly (``python3 tools/parity/test_runner.py``) or under
unittest. No oracle, probe binary or live server is touched: scheduling,
permits, isolation, seed derivation, normalization, first-divergence,
report rendering and count-bisection minimization are exercised through
the runner's real plan/execute/report/minimize APIs with tiny stub child
processes as *generic manifest jobs* (the runner's supported extension
point for arbitrary real commands), plus discovery/plan assertions over
the actual harnesses and scenario tables in this repo.

Every assertion is on an observable result: a report line, a plan argv,
an interval in a shared log, a minimized count that was re-run.
"""
import contextlib
import io
import json
import os
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import oracle_harness  # noqa: E402
import parity_shard  # noqa: E402
import runner  # noqa: E402

STUB = """
import sys, time
log, ident, sleep_s, exit_code = sys.argv[1], sys.argv[2], float(sys.argv[3]), int(sys.argv[4])
count = None
if '--count' in sys.argv:
    count = int(sys.argv[sys.argv.index('--count') + 1])
started = time.monotonic()
with open(log, 'a') as fh:
    fh.write(f'start {ident} {started:.3f}\\n')
time.sleep(sleep_s)
with open(log, 'a') as fh:
    fh.write(f'end {ident} {time.monotonic():.3f}\\n')
if count is not None:
    sys.exit(1 if count >= 5 else 0)
sys.exit(exit_code)
"""


class RunnerTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix='runner-test-'))
        self.stub = self.tmp / 'stub.py'
        self.stub.write_text(STUB)
        self.log = self.tmp / 'intervals.log'
        self.run_dir = self.tmp / 'run'

    def tearDown(self):
        import shutil
        shutil.rmtree(self.tmp, ignore_errors=True)

    def manifest(self, ident, *, sleep=0.0, exit_code=0, cpu=1, ram=100, exclusive=(), extra=()):
        return {'id': ident, 'kind': 'generic', 'cpu': cpu, 'ram_mib': ram,
                'exclusive': list(exclusive), 'timeout': 60,
                'cmd': [sys.executable, str(self.stub), str(self.log), ident, str(sleep), str(exit_code), *extra]}

    def plan_and_run(self, jobs, *, cpu=8, ram=8192, parallel=8, preflight='ok'):
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=1, kinds=('generic',),
                                 manifest_jobs=jobs, cpu_budget=cpu, ram_budget=ram, max_parallel=parallel)
        return runner.run_plan(plan, self.run_dir, preflight_status=preflight)

    def intervals(self):
        seen = {}
        for line in self.log.read_text().splitlines():
            kind, ident, stamp = line.split()
            seen.setdefault(ident, {})[kind] = float(stamp)
        return seen

    # -- discovery over the real tree -------------------------------------

    def test_discovery_finds_real_harnesses_with_real_flags(self):
        harnesses = runner.discover_harnesses()
        self.assertGreaterEqual(len(harnesses), 40)
        by_name = {h['name']: h for h in harnesses}
        loot = by_name['loot']
        self.assertTrue(loot['supports_seed'] and loot['supports_count'])
        self.assertEqual(loot['build_flag'], '--build')
        self.assertTrue((loot['path']).is_file())
        parse = by_name['command_parse']
        self.assertEqual(parse['build_flag'], '--work-dir')
        self.assertFalse(parse['supports_seed'])
        self.assertIn('--ticks', by_name['redstone_timing']['options'])
        self.assertTrue(by_name['block_update']['supports_count'], 'shared-parser harnesses inherit --count')

    def test_scenario_tables_are_the_real_ones(self):
        lockstep = runner.lockstep_scenarios()
        self.assertIn('mob_fall', lockstep)
        self.assertIn('tnt', lockstep)
        names, _method = runner.packet_scenarios()
        self.assertIn('inventory', names)
        self.assertGreaterEqual(len(names), 20)

    # -- seeds / normalization / divergence --------------------------------

    def test_derived_seeds_are_stable_distinct_and_bounded(self):
        self.assertEqual(runner.derive_seed(7, 'parity:loot'), runner.derive_seed(7, 'parity:loot'))
        self.assertNotEqual(runner.derive_seed(7, 'parity:loot'), runner.derive_seed(7, 'parity:xp'))
        self.assertNotEqual(runner.derive_seed(7, 'parity:loot'), runner.derive_seed(8, 'parity:loot'))
        self.assertTrue(0 <= runner.derive_seed(7, 'parity:loot') < 2**63)

    def test_normalizer_folds_only_volatile_identities(self):
        root = str(self.tmp)
        a = (f'case at {root}/build uuid 11111111-1111-1111-1111-111111111111 '
             f'at 2026-01-02T03:04:05Z bot Pd04299')
        b = (f'case at {root}/build uuid 22222222-2222-2222-2222-222222222222 '
             f'at 2027-12-31T23:59:59Z bot Pd07777')
        self.assertEqual(runner.normalize_text(a, self.tmp), runner.normalize_text(b, self.tmp))
        changed = a.replace('case', 'CASE')
        self.assertNotEqual(runner.normalize_text(a, self.tmp), runner.normalize_text(changed, self.tmp))
        two = ('11111111-1111-1111-1111-111111111111 22222222-2222-2222-2222-222222222222 '
               '11111111-1111-1111-1111-111111111111')
        self.assertEqual(runner.normalize_text(two), 'u1 u2 u1')

    def test_normalizer_never_masks_semantic_lookalikes(self):
        root = r'E:\NPv2\beichen\wt'
        a = runner.normalize_text(
            r'at E:\NPv2\beichen\wt\oracle.txt Bottle Bottom Both 1734567890', root)
        b = runner.normalize_text(
            'at e:/npv2/BEICHEN/WT/oracle.txt Bottle Bottom Both 1734567890', root)
        self.assertEqual(a, b, 'same root in either separator/case folds identically')
        self.assertIn('Bottle Bottom Both', a)
        # Semantic changes are never folded away.
        self.assertNotEqual(runner.normalize_text('x 1734567890'),
                            runner.normalize_text('x 1734567891'),
                            'epoch-looking integers are semantic values')
        self.assertNotEqual(runner.normalize_text('Bottle Bottom Both'),
                            runner.normalize_text('Bottom Bottle Both'))
        self.assertNotEqual(runner.normalize_text('Both'), runner.normalize_text('Bot'))
        # A longer sibling component is not the root.
        sibling = runner.normalize_text(r'E:\NPv2\beichen\wt2\build', root)
        self.assertIn('wt2', sibling)
        # Actual minted bot names still fold.
        self.assertEqual(runner.normalize_text('Pd04299 BotBlocksA LsKeepAb12 BEICHEN7'),
                         '<bot> <bot> <bot> <bot>')

    def test_parity_shard_partitions_exactly_once_and_rejects_bad_specs(self):
        rows = ['named-a', 'named-b'] + [f'generated-{i}' for i in range(20)]
        for n in range(1, 6):
            union = []
            for i in range(1, n + 1):
                with mock.patch.dict(os.environ, {'PARITY_SHARD': f'{i}/{n}'}):
                    union += parity_shard.shard(rows)
                    self.assertEqual(parity_shard.label(), f'{i}-{n}')
            self.assertEqual(sorted(union), sorted(rows), f'n={n}: disjoint and covering')
        with mock.patch.dict(os.environ):
            os.environ.pop('PARITY_SHARD', None)
            self.assertEqual(parity_shard.shard(rows), rows)
            self.assertEqual(parity_shard.label(), 'all')
        for spec in ['', '0/3', '4/3', '1/0', 'x', '1/2/3', '1.5/2']:
            with mock.patch.dict(os.environ, {'PARITY_SHARD': spec}):
                with self.assertRaises(ValueError, msg=spec):
                    parity_shard.shard(rows)
                with self.assertRaises(ValueError, msg=spec):
                    parity_shard.label()

    def test_preflight_oracle_names_include_draw_trace(self):
        names = runner._preflight_oracle_names()
        self.assertIn('DrawTrace', names)
        java_dir = runner.PARITY_DIR / 'java' / 'dev' / 'beichen' / 'parity'
        expected = sorted(p.stem for p in java_dir.glob('*.java')
                           if p.stem.startswith(('Vanilla', 'Parity')) or p.stem == 'DrawTrace')
        self.assertEqual(names, expected)

    def test_compile_oracle_serializes_concurrent_writers(self):
        cache = self.tmp / 'cache'
        java_root = self.tmp / 'java'
        package = java_root / 'dev' / 'beichen' / 'parity'
        package.mkdir(parents=True)
        for name in ('Alpha', 'Beta'):
            (package / f'{name}.java').write_text(f'class {name} {{}}\n')
        intervals = []
        intervals_lock = threading.Lock()

        def fake_run_logged(command, log_dir, name, **kwargs):
            started = time.time()
            time.sleep(0.25)
            out = Path(command[command.index('-d') + 1])
            out.mkdir(parents=True, exist_ok=True)
            for arg in command:
                if str(arg).endswith('.java'):
                    (out / (Path(arg).stem + '.class')).write_text('x', encoding='utf-8')
            with intervals_lock:
                intervals.append((started, time.time(), name))
            Path(log_dir).mkdir(parents=True, exist_ok=True)
            return Path(log_dir) / f'{name}.log'

        errors = []
        barrier = threading.Barrier(2)

        def worker(name):
            try:
                barrier.wait(timeout=10)
                oracle_harness.compile_oracle('testrel', [name])
            except BaseException as exc:  # reported by the main thread
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(name,)) for name in ('Alpha', 'Beta')]
        with mock.patch.object(oracle_harness, 'CACHE', cache), \
                mock.patch.object(oracle_harness, 'JAVA_ROOT', java_root), \
                mock.patch.object(oracle_harness, 'run_logged', fake_run_logged), \
                mock.patch.object(oracle_harness.pin, 'javac', lambda _id: 'fake-javac'), \
                mock.patch.object(oracle_harness.pin, 'classpath', lambda _id: ''), \
                mock.patch.object(oracle_harness.pin, 'pin', lambda _id: {'java_major': 21}):
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join(timeout=30)
        self.assertEqual(errors, [])
        self.assertEqual(len(intervals), 2)
        intervals.sort()
        self.assertGreaterEqual(intervals[1][0], intervals[0][1] - 0.05,
                                f'javac writers overlapped: {intervals}')
        stamp = (cache / 'testrel' / 'classes' / 'compiled.txt').read_text(encoding='utf-8')
        self.assertTrue({'Alpha', 'Beta'} <= set(stamp.split()[2:]),
                        f'stamp lost a writer update: {stamp!r}')
        for name in ('Alpha', 'Beta'):
            self.assertTrue((cache / 'testrel' / 'classes' / f'{name}.class').is_file())

    # -- bounded javac log name (full preflight list, cold/stale/concurrent) --

    def _oracle_package(self, java_root, names):
        package = java_root / 'dev' / 'beichen' / 'parity'
        package.mkdir(parents=True, exist_ok=True)
        for name in names:
            (package / f'{name}.java').write_text(f'class {name} {{}}\n', encoding='utf-8')
        return package

    def _fake_run_logged(self, calls, delay=0.0):
        """A `run_logged` stand-in that really creates `<log_dir>/<name>.log`.

        Creating the file (not just returning its path) is the point:
        that open is what failed with a >255-byte component on the
        full preflight list. Each call appends
        `(name, log_path, started, ended)` to `calls`.
        """
        lock = threading.Lock()

        def fake_run_logged(command, log_dir, name, **kwargs):
            started = time.time()
            if delay:
                time.sleep(delay)
            log_path = Path(log_dir) / f'{name}.log'
            log_path.parent.mkdir(parents=True, exist_ok=True)
            log_path.write_text('fake javac\n', encoding='utf-8')
            out = Path(command[command.index('-d') + 1])
            out.mkdir(parents=True, exist_ok=True)
            for arg in command:
                if str(arg).endswith('.java'):
                    (out / (Path(arg).stem + '.class')).write_text('x', encoding='utf-8')
            with lock:
                calls.append((name, log_path, started, time.time()))
            return log_path

        return fake_run_logged

    @contextlib.contextmanager
    def _patched_compile(self, cache, java_root, fake_run_logged):
        with mock.patch.object(oracle_harness, 'CACHE', cache), \
                mock.patch.object(oracle_harness, 'JAVA_ROOT', java_root), \
                mock.patch.object(oracle_harness, 'run_logged', fake_run_logged), \
                mock.patch.object(oracle_harness.pin, 'javac', lambda _id: 'fake-javac'), \
                mock.patch.object(oracle_harness.pin, 'classpath', lambda _id: ''), \
                mock.patch.object(oracle_harness.pin, 'pin', lambda _id: {'java_major': 21}):
            yield

    def test_javac_log_name_bounded_and_stable_for_full_preflight(self):
        names = runner._preflight_oracle_names()
        self.assertGreaterEqual(len(names), 40)
        name = oracle_harness._javac_log_name(names)
        # `run_logged` appends `.log`: the whole component must fit.
        self.assertLessEqual(len(f'{name}.log'.encode('utf-8')), 255)
        self.assertEqual(name, oracle_harness._javac_log_name(names))
        # Same set in any order -> same stable name (hashed path).
        self.assertEqual(name, oracle_harness._javac_log_name(tuple(reversed(names))))
        swapped = [*names[:-1], 'ParityNope']
        self.assertNotEqual(name, oracle_harness._javac_log_name(swapped))
        # Short lists keep the readable joined name.
        self.assertEqual(oracle_harness._javac_log_name(('ParityData',)), 'javac-ParityData')
        self.assertEqual(oracle_harness._javac_log_name(('ParityData', 'DrawTrace')),
                         'javac-ParityData-DrawTrace')

    def test_compile_oracle_full_preflight_cold_and_stale_bounded_log(self):
        names = runner._preflight_oracle_names()
        cache = self.tmp / 'cache'
        java_root = self.tmp / 'java'
        package = self._oracle_package(java_root, names)
        calls = []
        stamp = cache / 'testrel' / 'classes' / 'compiled.txt'
        with self._patched_compile(cache, java_root, self._fake_run_logged(calls)):
            # Cold: no stamp at all, `javac` must run under a bounded name.
            oracle_harness.compile_oracle('testrel', names)
            self.assertEqual(len(calls), 1)
            cold_name, cold_log = calls[0][0], calls[0][1]
            self.assertLessEqual(len(cold_log.name.encode('utf-8')), 255)
            self.assertTrue(cold_log.is_file())
            self.assertEqual(set(stamp.read_text(encoding='utf-8').split()[2:]), set(names))
            for name in names:
                self.assertTrue((cache / 'testrel' / 'classes' / f'{name}.class').is_file(), name)
            # Stale: a source newer than the stamp's recorded mtime
            # forces a recompile — under the same stable log name.
            recorded = float(stamp.read_text(encoding='utf-8').split()[1])
            stale_source = package / f'{names[0]}.java'
            os.utime(stale_source, (recorded + 10, recorded + 10))
            oracle_harness.compile_oracle('testrel', names)
            self.assertEqual(len(calls), 2)
            self.assertEqual(calls[1][0], cold_name)
            self.assertTrue(calls[1][1].is_file())
            self.assertGreater(float(stamp.read_text(encoding='utf-8').split()[1]), recorded)
            # Warm again: the refreshed stamp suppresses `javac`.
            oracle_harness.compile_oracle('testrel', names)
            self.assertEqual(len(calls), 2)

    def test_compile_oracle_concurrent_full_preflight_halves(self):
        names = runner._preflight_oracle_names()
        cache = self.tmp / 'cache'
        java_root = self.tmp / 'java'
        self._oracle_package(java_root, names)
        calls = []
        errors = []
        barrier = threading.Barrier(2)

        def worker(subset):
            try:
                barrier.wait(timeout=10)
                oracle_harness.compile_oracle('testrel', list(subset))
            except BaseException as exc:  # reported by the main thread
                errors.append(exc)

        with self._patched_compile(cache, java_root, self._fake_run_logged(calls, delay=0.25)):
            threads = [threading.Thread(target=worker, args=(half,))
                       for half in (names[::2], names[1::2])]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join(timeout=30)
        self.assertEqual(errors, [])
        self.assertEqual(len(calls), 2)
        intervals = sorted((started, ended) for _, _, started, ended in calls)
        self.assertGreaterEqual(intervals[1][0], intervals[0][1] - 0.05,
                                f'javac writers overlapped: {intervals}')
        # Each half alone still exceeds the old joined-name limit:
        # both logs must be bounded, distinct, and really created.
        self.assertEqual(len({name for name, *_ in calls}), 2)
        for name, log_path, _, _ in calls:
            self.assertLessEqual(len(f'{name}.log'.encode('utf-8')), 255)
            self.assertTrue(log_path.is_file(), log_path)
        stamp = (cache / 'testrel' / 'classes' / 'compiled.txt').read_text(encoding='utf-8')
        self.assertEqual(set(stamp.split()[2:]), set(names))

    def test_case_identity_reuse_across_lines(self):
        a = '11111111-1111-1111-1111-111111111111'
        b = '22222222-2222-2222-2222-222222222222'
        self.assertIsNone(runner.first_case_divergence([[a, a]], [[b, b]]))
        self.assertEqual(runner.first_case_divergence([[a, a]], [[a, b]])['line'], 2)

    def test_spawn_uses_only_planned_shard_and_trace_settings(self):
        stale = dict(PARITY_SHARD='1/7', PARITY_RNG_TRACE='old', BEICHEN_RNG_TRACE='old')
        job = dict(build_dir=self.tmp, log=self.log, cwd=self.tmp,
                   argv=[sys.executable, '-c', 'import os; print(*(os.getenv(k) for k in '
                         '("PARITY_SHARD", "PARITY_RNG_TRACE", "BEICHEN_RNG_TRACE")))'])
        with mock.patch.dict(os.environ, stale):
            for env, expected in [({}, 'None None None'), ({'PARITY_SHARD': '2/2'}, '2/2 None None')]:
                proc, log = runner._spawn(dict(job, env=env), self.run_dir)
                with log:
                    self.assertEqual(proc.wait(timeout=10), 0)
                self.assertEqual(self.log.read_text().strip(), expected)

    def test_first_case_divergence_names_case_and_line(self):
        oracle = 'case 0\nsame\ncase 1\nline a\nline b\ncase 2\nx\n'
        probe = 'case 0\nsame\ncase 1\nline a\nline CHANGED\ncase 2\nx\n'
        div = runner.first_case_divergence(runner.split_cases(oracle), runner.split_cases(probe))
        self.assertEqual(div['index'], 1)
        self.assertEqual(div['line'], 2)
        self.assertEqual(div['probe'], 'line CHANGED')
        self.assertIsNone(runner.first_case_divergence(runner.split_cases(oracle), runner.split_cases(oracle)))

    def test_rng_trace_comparison_reports_first_differing_draw(self):
        oracle = self.tmp / 'rng-oracle.txt'
        probe = self.tmp / 'rng-probe.txt'
        oracle.write_text('case 0\nnextInt 42\nnextDouble 0.5\n')
        probe.write_text('case 0\nnextInt 42\nnextDouble 0.25\n')
        div = runner.compare_rng_traces(oracle, probe)
        self.assertFalse(div['identical'])
        self.assertIn('0.25', div['detail'])
        probe.write_text(oracle.read_text())
        self.assertTrue(runner.compare_rng_traces(oracle, probe)['identical'])
        self.assertIsNone(runner.compare_rng_traces(oracle, self.tmp / 'missing.txt'))

    def test_later_rng_divergence_overrides_passing_process(self):
        for i in range(2):
            dest = self.tmp / f'round-{i}'
            dest.mkdir()
            (dest / 'oracle-rng.trace').write_text('case 0\nnextInt 42\n')
            (dest / 'probe-rng.trace').write_text(f'case 0\nnextInt {42+i}\n')
        job = dict(build_dir=str(self.tmp), kind='manifest', id='rng', artifacts=[],
                   meta={}, log=str(self.tmp / 'job.log'), reproduce='run')
        report = runner._result(job, 'pass', 0, 0)
        self.assertEqual(report['status'], 'fail')
        self.assertIn('round-1', report['rng_first_divergence']['probe_trace'])
        (dest / 'oracle-rng.trace').unlink()
        self.assertEqual(runner._result(job, 'pass', 0, 0)['status'], 'error')

    def test_bisect_min_count_finds_threshold_with_few_attempts(self):
        calls = []
        def fails(count):
            calls.append(count)
            return count >= 7
        minimized, verified, tried = runner.bisect_min_count(fails, 100)
        self.assertEqual(minimized, 7)
        self.assertTrue(verified)
        self.assertLessEqual(len(calls), 9)
        self.assertEqual(len(calls), len(set(calls)), 'each count is run at most once')

    def test_bisect_min_count_never_invents_a_reduction(self):
        minimized, verified, _tried = runner.bisect_min_count(lambda c: False, 50)
        self.assertEqual((minimized, verified), (50, False))

    # -- plans --------------------------------------------------------------

    def test_parity_plan_pins_seed_count_and_isolated_build(self):
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=9, kinds=('parity',),
                                 only=('loot',), count=123)
        (job,) = plan['jobs']
        self.assertEqual(job['id'], 'parity:loot')
        seed = runner.derive_seed(9, 'parity:loot')
        self.assertIn(str(seed), job['argv'])
        self.assertEqual(job['argv'][job['argv'].index('--count') + 1], '123')
        build = job['argv'][job['argv'].index('--build') + 1]
        self.assertTrue(build.startswith(str(self.run_dir)), build)
        self.assertEqual(job['meta']['seed'], seed)
        self.assertIn('--build', job['reproduce'])

    def test_shards_split_count_deterministically(self):
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=3, kinds=('parity',),
                                 only=('loot',), count=100, shards=3)
        counts = [int(j['argv'][j['argv'].index('--count') + 1]) for j in plan['jobs']]
        self.assertEqual(counts, [34, 33, 33])
        # Count slices are the partition: PARITY_SHARD must never also be
        # set, or a shard-aware harness would slice its cases a second time.
        self.assertTrue(all('PARITY_SHARD' not in j['env'] for j in plan['jobs']), plan['jobs'])
        seeds = [j['meta']['seed'] for j in plan['jobs']]
        self.assertEqual(seeds, [runner.derive_seed(3, j['id']) for j in plan['jobs']])
        self.assertEqual(len(set(seeds)), 3, 'each count slice gets its own seed')
        builds = {j['build_dir'] for j in plan['jobs']}
        self.assertEqual(len(builds), 3, 'shards never share a build dir')
        self.assertEqual(sum(counts), 100, 'count rows covered exactly once')

    def test_count_zero_is_one_named_only_job_without_shard_env(self):
        for shards in (1, 3):
            plan = runner.build_plan(run_dir=self.run_dir, master_seed=3, kinds=('parity',),
                                     only=('loot',), count=0, shards=shards)
            (job,) = plan['jobs']
            self.assertEqual(job['argv'][job['argv'].index('--count') + 1], '0')
            self.assertNotIn('PARITY_SHARD', job['env'],
                             'count=0 must not slice the named cases down to one shard')

    def test_shards_beyond_count_drop_zero_width_slices(self):
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=3, kinds=('parity',),
                                 only=('loot',), count=2, shards=3)
        counts = [int(j['argv'][j['argv'].index('--count') + 1]) for j in plan['jobs']]
        self.assertEqual(counts, [1, 1], 'a zero-width shard would only re-emit named cases')
        self.assertTrue(all('PARITY_SHARD' not in j['env'] for j in plan['jobs']))

    def test_noncount_harness_shards_run_once_unpartitioned(self):
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=3, kinds=('parity',),
                                 only=('command_parse',), shards=3)
        (job,) = plan['jobs']
        self.assertNotIn('PARITY_SHARD', job['env'])
        self.assertTrue(any('shards ignored' in w for w in plan['warnings']), plan['warnings'])

    def _fake_root(self):
        root = self.tmp / 'fake-root'
        parity = root / 'tools' / 'parity'
        parity.mkdir(parents=True)

        def write(name, declared, extra_options):
            options = ''.join(f"p.add_argument('{opt}', type=int, default={default})\n"
                              for opt, default in extra_options)
            (parity / f'test_{name}_parity.py').write_text(
                "import argparse\n"
                + (f"PARITY_SHARDS = {declared}\n" if declared else "")
                + "p = argparse.ArgumentParser()\n"
                + "p.add_argument('--build')\n"
                + options)

        write('fake_declared', 3, [])
        write('fake_count', 2, [('--count', 100), ('--seed', 1)])
        return root

    def test_declared_parity_shards_emit_exactly_once_jobs(self):
        root = self._fake_root()
        for shards in (1, 5):
            plan = runner.build_plan(run_dir=self.run_dir, master_seed=4, kinds=('parity',),
                                     only=('fake_declared',), shards=shards, root=root)
            self.assertEqual([j['env']['PARITY_SHARD'] for j in plan['jobs']], ['1/3', '2/3', '3/3'])
            self.assertTrue(all('--count' not in j['argv'] for j in plan['jobs']))
            self.assertEqual(len({j['build_dir'] for j in plan['jobs']}), 3)
            self.assertEqual(len({j['meta']['seed'] for j in plan['jobs']}), 3)
        self.assertTrue(any('PARITY_SHARDS=3 governs' in w for w in plan['warnings']), plan['warnings'])

    def test_declared_shards_on_count_harness_never_double_slices(self):
        root = self._fake_root()
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=4, kinds=('parity',),
                                 only=('fake_count',), count=100, shards=4, root=root)
        counts = [int(j['argv'][j['argv'].index('--count') + 1]) for j in plan['jobs']]
        self.assertEqual(counts, [25, 25, 25, 25])
        self.assertTrue(all('PARITY_SHARD' not in j['env'] for j in plan['jobs']))
        self.assertTrue(any('PARITY_SHARDS=2 ignored' in w for w in plan['warnings']), plan['warnings'])

    def test_lockstep_packet_save_plans_are_pinned_and_isolated(self):
        plan = runner.build_plan(
            run_dir=self.run_dir, master_seed=5, kinds=('lockstep', 'packet', 'save'),
            ours='127.0.0.1:25760:smoke', oracle='127.0.0.1:25561:oracle@25560',
            packet_ours='127.0.0.1:25660:25760:smoke', packet_oracle='127.0.0.1:25590:25591:oracle',
            packet_scenarios_arg=['inventory'], lockstep_scenarios_arg=['mob_fall'], ticks=12)
        by_id = {j['id']: j for j in plan['jobs']}
        lockstep = by_id['lockstep:mob_fall']
        self.assertEqual(lockstep['argv'][-1], 'mob_fall')
        self.assertIn(str(runner.derive_seed(5, 'lockstep:mob_fall')), lockstep['argv'])
        self.assertEqual(lockstep['argv'][lockstep['argv'].index('--ticks') + 1], '12')
        self.assertTrue(lockstep['argv'][lockstep['argv'].index('--out-dir') + 1].startswith(str(self.run_dir)))
        self.assertTrue(lockstep['exclusive'], 'lockstep jobs hold their endpoints exclusively')
        packet = by_id['packet:inventory']
        self.assertIn('--pin', packet['argv'])
        self.assertIn(str(runner.derive_seed(5, 'packet:inventory')), packet['argv'])
        self.assertTrue(packet['argv'][packet['argv'].index('--json') + 1].startswith(str(self.run_dir)))
        save = by_id['save:roundtrip']
        self.assertTrue(save['argv'][save['argv'].index('--scratch') + 1].startswith(str(self.run_dir)))
        self.assertTrue(save['argv'][save['argv'].index('--slot') + 1].isdigit())

    def test_invalid_lockstep_reference_is_not_a_reproducible_difference(self):
        plan = runner.build_plan(run_dir=self.run_dir, kinds=('lockstep',),
                                 lockstep_scenarios_arg=['smp_farm_piglin_barter'])
        job, = plan['jobs']
        artifact = Path(job['build_dir']) / 'smp_farm_piglin_barter.json'
        artifact.parent.mkdir(parents=True, exist_ok=True)
        artifact.write_text(json.dumps({'status': 'error', 'error': 'invalid reference'}))
        error = runner._result(job, 'fail', 2, 1)
        self.assertEqual(error['status'], 'error')
        self.assertNotIn('first_divergence', error)
        artifact.write_text(json.dumps({'status': 'diverged', 'divergence': {
            'tick': 650, 'field': 'barter', 'ours': 'Test failed', 'oracle': 'Test passed'}}))
        diff = runner._result(job, 'fail', 1, 1)
        self.assertEqual(diff['status'], 'fail')
        self.assertEqual(diff['first_divergence']['tick'], 650)
        # Reusing a directory after a boot error cannot revive an old diff.
        self.assertNotIn('first_divergence', runner._result(job, 'fail', 2, 1))

    def test_rng_trace_plan_sets_both_env_vars_under_the_build_dir(self):
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=1, kinds=('parity',),
                                 only=('block_update',), rng_trace=True)
        (job,) = plan['jobs']
        self.assertTrue(job['env']['PARITY_RNG_TRACE'].startswith(job['build_dir']))
        self.assertTrue(job['env']['BEICHEN_RNG_TRACE'].startswith(job['build_dir']))
        self.assertIn('--trace-rng', job['argv'],
                      'shared-parser harnesses verify traces in-harness via draw_trace_harness')

    # -- scheduler: permits, exclusivity, isolation ------------------------

    def test_cpu_permits_serialize_overcommitted_jobs(self):
        jobs = [self.manifest(f'job{i}', sleep=0.4, cpu=2) for i in range(3)]
        report = self.plan_and_run(jobs, cpu=2, ram=8192, parallel=3)
        self.assertEqual(report['summary']['pass'], 3)
        spans = self.intervals()
        ordered = sorted(spans.values(), key=lambda s: s['start'])
        for prev, cur in zip(ordered, ordered[1:]):
            self.assertGreaterEqual(cur['start'], prev['end'] - 0.05,
                                    f'CPU permits overcommitted: {prev} vs {cur}')

    def test_ram_permits_serialize_overcommitted_jobs(self):
        jobs = [self.manifest(f'job{i}', sleep=0.4, ram=600) for i in range(3)]
        report = self.plan_and_run(jobs, cpu=8, ram=1000, parallel=3)
        self.assertEqual(report['summary']['pass'], 3)
        spans = sorted(self.intervals().values(), key=lambda s: s['start'])
        for prev, cur in zip(spans, spans[1:]):
            self.assertGreaterEqual(cur['start'], prev['end'] - 0.05,
                                    f'RAM permits overcommitted: {prev} vs {cur}')

    def test_exclusive_key_serializes_even_with_free_permits(self):
        jobs = [self.manifest(f'job{i}', sleep=0.4, exclusive=('oracle:endpoint',)) for i in range(2)]
        report = self.plan_and_run(jobs, cpu=8, ram=8192, parallel=2)
        self.assertEqual(report['summary']['pass'], 2)
        spans = sorted(self.intervals().values(), key=lambda s: s['start'])
        self.assertGreaterEqual(spans[1]['start'], spans[0]['end'] - 0.05)

    def test_unblocked_jobs_actually_run_in_parallel(self):
        jobs = [self.manifest(f'job{i}', sleep=0.6) for i in range(2)]
        started = time.monotonic()
        report = self.plan_and_run(jobs, cpu=8, ram=8192, parallel=2)
        elapsed = time.monotonic() - started
        self.assertEqual(report['summary']['pass'], 2)
        self.assertLess(elapsed, 1.1, f'two 0.6s jobs ran sequentially ({elapsed:.2f}s)')
        spans = self.intervals()
        self.assertLess(spans['job0']['start'], spans['job1']['end'])
        self.assertLess(spans['job1']['start'], spans['job0']['end'])

    def test_failure_is_isolated_and_reported(self):
        jobs = [self.manifest('bad', exit_code=3), self.manifest('good')]
        report = self.plan_and_run(jobs)
        self.assertEqual(report['summary']['fail'], 1)
        self.assertEqual(report['summary']['pass'], 1)
        by_id = {r['id']: r for r in report['jobs']}
        self.assertEqual(by_id['bad']['exit_code'], 3)
        self.assertIn('log_tail', by_id['bad'])
        text, code = runner.render_report(self.run_dir)
        self.assertEqual(code, 1)
        self.assertIn('fail    bad', text.replace('generic:bad', 'bad').replace('bad', 'bad'))
        self.assertIn('bad', text)
        self.assertIn('good', text)

    def test_over_budget_job_fails_fast_instead_of_deadlocking(self):
        jobs = [self.manifest('huge', cpu=99), self.manifest('small')]
        report = self.plan_and_run(jobs, cpu=2)
        by_id = {r['id']: r for r in report['jobs']}
        self.assertEqual(by_id['huge']['status'], 'error')
        self.assertIn('budget', by_id['huge']['note'])
        self.assertEqual(by_id['small']['status'], 'pass')

    def test_preflight_failure_skips_only_parity_jobs(self):
        jobs = [self.manifest('parity-loot'), self.manifest('other')]
        jobs[0]['kind'] = 'parity'
        plan = runner.build_plan(run_dir=self.run_dir, master_seed=1, kinds=('generic',),
                                 manifest_jobs=jobs)
        report = runner.run_plan(plan, self.run_dir, preflight_status='boom')
        by_id = {r['id']: r for r in report['jobs']}
        self.assertEqual(by_id['parity-loot']['status'], 'skipped')
        self.assertEqual(by_id['other']['status'], 'pass')

    def test_each_job_gets_its_own_log_and_plan_is_recorded(self):
        report = self.plan_and_run([self.manifest('a'), self.manifest('b')])
        plan = json.loads((self.run_dir / 'plan.json').read_text())
        self.assertEqual([j['id'] for j in plan['jobs']], ['a', 'b'])
        for result in report['jobs']:
            self.assertTrue(Path(result['log']).is_file(), result)

    # -- minimize / reproduce ----------------------------------------------

    def test_minimize_bisects_count_and_reverifies_failure(self):
        job = self.manifest('counter', extra=('--count', '40'))
        job['minimize_arg'] = '--count'
        report = self.plan_and_run([job])
        self.assertEqual(report['summary']['fail'], 1, report)
        out = runner.minimize_run(self.run_dir, job_id='counter')
        (record,) = out['jobs']
        self.assertTrue(record['still_fails'], record)
        self.assertEqual(record['minimized_value'], 5)
        self.assertEqual(record['original_status'], 'fail')
        self.assertTrue((self.run_dir / 'minimize' / 'report.json').is_file())

    def test_reproduce_prints_the_recorded_command(self):
        self.plan_and_run([self.manifest('bad', exit_code=2)])
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            code = runner.main(['reproduce', str(self.run_dir)])
        self.assertEqual(code, 0)
        self.assertIn('stub.py', buffer.getvalue())
        self.assertIn('bad', buffer.getvalue())

    def test_unmatched_filter_cannot_publish_an_empty_green_run(self):
        with self.assertRaisesRegex(SystemExit, 'no jobs matched'):
            runner.main(['run', '--kind', 'parity', '--only', 'nonexistent_harness',
                         '--run-dir', str(self.run_dir)])
        self.assertFalse((self.run_dir / 'report.json').exists())

    def test_dry_run_plan_via_cli_writes_no_report(self):
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            code = runner.main(['run', '--kind', 'parity', '--only', 'loot',
                                '--count', '10', '--run-dir', str(self.run_dir), '--dry-run'])
        self.assertEqual(code, 0)
        plan = json.loads((self.run_dir / 'plan.json').read_text())
        self.assertEqual([j['id'] for j in plan['jobs']], ['parity:loot'])
        self.assertFalse((self.run_dir / 'report.json').exists())


if __name__ == '__main__':
    unittest.main(verbosity=2)
