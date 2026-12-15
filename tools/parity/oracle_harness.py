"""Shared plumbing for single-oracle differential harnesses.

derived from horizon-rust/horizon tools/oracle_harness.py at ce5086e, MIT

A harness supplies a Java oracle (compiled against the pinned release jar and
its libraries), a Rust probe binary, and a text input; both programs write one
result line per input case and the outputs must be byte-identical.

Differences from Horizon's copy: the pinned release, its classpath and its
`javac`/`java` come from [`pin`] instead of `lab`/`test_rust_parity`; the Rust
side is one probe binary (`crates/parity-probe`) rather than one cargo example per
oracle; the per-run report is written next to the outputs; and the fixture cache
(`facts.json`, the block and fluid tags) is built here from the pinned jar with
the `ParityFacts` oracle instead of a `horizon-prepare` run.
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
import zipfile

try:
    from . import pin, draw_trace_harness
except ImportError:
    import pin
    import draw_trace_harness

ROOT = pin.ROOT
DATA_DIR = Path(os.environ.get('BEICHEN_DATA_DIR') or (ROOT / 'vanilla-data'))
JAVA_ROOT = ROOT / 'tools' / 'parity' / 'java'
CACHE = Path(os.environ.get('PARITY_CACHE') or (ROOT / '.local' / 'parity'))


# ---------------------------------------------------------------------------
# Running things
# ---------------------------------------------------------------------------

def run(command, cwd=None, timeout=3600, env=None, check=True):
    """Run one command, echoing its tail on failure (no hidden subprocess errors)."""
    done = subprocess.run([str(c) for c in command], cwd=cwd or ROOT, capture_output=True, text=True,
                          timeout=timeout, env={**os.environ, **(env or {})})
    if check and done.returncode:
        tail = (done.stdout + done.stderr)[-4000:].strip()
        raise SystemExit(f'{Path(str(command[0])).name} {command[1] if len(command) > 1 else ""} failed '
                         f'({done.returncode})\n{tail}')
    return done


def run_logged(command, log_dir, name, **kwargs):
    """Run `command` with its output appended to `<log_dir>/<name>.log`."""
    log_dir = Path(log_dir)
    log_dir.mkdir(parents=True, exist_ok=True)
    with (log_dir / f'{name}.log').open('w') as log:
        done = subprocess.run([str(c) for c in command], cwd=str(kwargs.pop('cwd', ROOT)),
                              stdout=log, stderr=subprocess.STDOUT, **kwargs)
    if done.returncode:
        text = (log_dir / f'{name}.log').read_text(encoding='utf-8', errors='replace')[-4000:]
        raise SystemExit(f'{name} failed ({done.returncode}): {log_dir / (name + ".log")}\n{text}')
    return log_dir / f'{name}.log'


def cargo(*arguments, **kwargs):
    """Run `cargo …` in the workspace root."""
    return run(['cargo', *arguments], **kwargs)


# ---------------------------------------------------------------------------
# Fixtures: what the oracle reads, built from the pinned release
# ---------------------------------------------------------------------------

FIXTURE_FILES = ('facts.json', 'block-tags.json')


def resources(id=None):
    """The fixture directory for the pinned release (`.local/parity/<id>/`)."""
    return CACHE / (id or pin.target())


def _jar_text(jar, prefix):
    """`{id: text}` for every `.json` under `prefix` in `jar` (a data-pack dir)."""
    out = {}
    with zipfile.ZipFile(jar) as archive:
        for name in sorted(archive.namelist()):
            if name.startswith(prefix) and name.endswith('.json'):
                stem = name[len(prefix):-len('.json')]
                out['minecraft:' + stem] = archive.read(name).decode('utf-8')
    return out


@contextlib.contextmanager
def _cache_lock(path):
    """Exclusive advisory lock on `path`, across processes and threads.

    Parallel runner jobs (and parallel direct harness runs) share one class
    and fixture cache: without this, concurrent `javac` writers truncate
    each other's class files and the read-modify-write stamp loses names.
    The lock file itself is never read; it only has to exist.
    """
    path.parent.mkdir(parents=True, exist_ok=True)
    handle = open(path, 'a+')
    locked = False
    try:
        if os.name == 'nt':
            import msvcrt
            # LK_LOCK blocks only briefly before raising; retry until held.
            while True:
                try:
                    msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
                    locked = True
                    break
                except OSError:
                    time.sleep(0.05)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
            locked = True
        yield
    finally:
        if locked:
            try:
                if os.name == 'nt':
                    import msvcrt
                    msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
                else:
                    import fcntl
                    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
            except OSError:
                pass
        handle.close()


def fixtures(id=None, force=False):
    """Build (once per release) the block tags, fluid tags and facts the oracles read.

    Serialized on a per-release lock file: a cold cache built by parallel
    jobs must not interleave truncated fixture writes (the runner preflight
    normally wins this race once, sequentially, before jobs spawn)."""
    id = id or pin.target()
    with _cache_lock(resources(id) / '.fixtures.lock'):
        return _fixtures_build(id, force)


def _fixtures_build(id, force=False):
    id = id or pin.target()
    root = resources(id)
    stamp = root / 'release.txt'
    fingerprint = f'{id} {hashlib.sha256((JAVA_ROOT / "dev/beichen/parity/ParityData.java").read_bytes()).hexdigest()}'
    if not force and stamp.is_file() and stamp.read_text().strip() == fingerprint and all(
            (root / name).is_file() for name in FIXTURE_FILES):
        return root
    root.mkdir(parents=True, exist_ok=True)
    jar = pin.inner_jar(id)
    # `data/minecraft/tags/block/**` -> one JSON object of `{tag id: file text}`,
    # the shape `ParityData.bindBlockTags` reads (Horizon ships the same file).
    (root / 'block-tags.json').write_text(json.dumps(_jar_text(jar, 'data/minecraft/tags/block/')),
                                          encoding='utf-8')
    fluid = root / 'data' / 'minecraft' / 'tags' / 'fluid'
    fluid.mkdir(parents=True, exist_ok=True)
    for name, text in _jar_text(jar, 'data/minecraft/tags/fluid/').items():
        (fluid / (name.removeprefix('minecraft:') + '.json')).write_text(text, encoding='utf-8')
    compile_oracle(id, ['ParityData', 'ParityFacts'])
    run_logged([pin.java(id), '-Xmx2g', '-Djava.awt.headless=true', '-cp',
                str(classes(id)) + os.pathsep + pin.classpath(id),
                'dev.beichen.parity.ParityFacts', 'export', str(root / 'facts.json')],
               root, 'facts')
    stamp.write_text(fingerprint, encoding='utf-8')
    return root


# ---------------------------------------------------------------------------
# Oracle: javac/java over the pinned classpath
# ---------------------------------------------------------------------------

def classes(id=None):
    return CACHE / (id or pin.target()) / 'classes'


# Readable `javac-…` log names are kept only up to this many bytes;
# past it a digest name is used instead (see `_javac_log_name`).
_JAVAC_LOG_NAME_MAX_BYTES = 100


def _javac_log_name(names):
    """Stable, bounded `javac` log name for `run_logged` (which appends `.log`).

    Joining every name — the runner preflight warms all 42 oracle
    classes in one `compile_oracle` call — produces a filename
    component far past the 255-byte limit, so the log open failed on
    cold/stale caches (a warm cache returns before `javac` and never
    hit it). Short lists keep the readable joined name; long lists
    use `javac-<count>-<digest>` over the sorted names: bounded well
    under the limit regardless of cache-path depth, deterministic
    across processes (no `PYTHONHASHSEED` dependence), and identical
    for the same name set in any order.
    """
    names = tuple(names)
    candidate = 'javac-' + '-'.join(names)
    if len(candidate.encode('utf-8')) <= _JAVAC_LOG_NAME_MAX_BYTES:
        return candidate
    digest = hashlib.sha256('\0'.join(sorted(names)).encode('utf-8')).hexdigest()
    return f'javac-{len(names)}-{digest[:32]}'


def compile_oracle(id=None, names=('ParityData',)):
    """Compile `dev.beichen.parity.<name>` for every `name` into the class cache."""
    id = id or pin.target()
    out = classes(id)
    out.mkdir(parents=True, exist_ok=True)
    sources = [JAVA_ROOT / 'dev' / 'beichen' / 'parity' / f'{name}.java' for name in names]
    missing = [str(path) for path in sources if not path.is_file()]
    if missing:
        raise SystemExit(f'no such oracle source: {", ".join(missing)}')
    # The whole stamp read -> javac -> stamp write sequence is serialized:
    # `javac -d` targets one shared class directory, so two writers racing
    # can truncate each other's class files, and the stamp's
    # read-modify-write of the compiled-name set would lose updates.
    with _cache_lock(out / '.compile.lock'):
        # `ParityData` and `ParityFacts` are one framework: every oracle compiles
        # against the same generated data, so a change in any of them invalidates
        # the whole class directory.
        newest = max(path.stat().st_mtime
                     for path in (JAVA_ROOT / 'dev' / 'beichen' / 'parity').glob('*.java') if path.is_file())
        # The stamp records the release, the source mtime and every class it
        # compiled: a second oracle needs its own class file, after which both
        # share the directory.
        stamp = out / 'compiled.txt'
        fields = stamp.read_text(encoding='utf-8').split() if stamp.is_file() else []
        done = set(fields[2:])
        if fields[:1] == [id] and len(fields) > 1 and float(fields[1]) >= newest and set(names) <= done:
            return out
        if not (fields[:1] == [id] and len(fields) > 1 and float(fields[1]) >= newest):
            done = set()
        run_logged([pin.javac(id), '--release', str(pin.pin(id)['java_major']), '-proc:none', '-nowarn',
                    '-sourcepath', str(JAVA_ROOT), '-cp', pin.classpath(id), '-d', str(out), *sources],
                   CACHE / id, _javac_log_name(names))
        # Publish the stamp atomically (temp file + rename) so no reader can
        # observe a truncated stamp even outside the lock.
        tmp = stamp.with_name(stamp.name + '.tmp')
        tmp.write_text(' '.join([id, str(newest), *sorted(done | set(names))]), encoding='utf-8')
        os.replace(tmp, stamp)
        return out


def java_run(id, main_class, arguments, log_dir, name, jvm=(), timeout=3600, env=None):
    """Run one oracle main class against the pinned classpath."""
    return run_logged([pin.java(id), '-Xmx2g', '-Djava.awt.headless=true', *jvm, '-cp',
                       str(classes(id)) + os.pathsep + pin.classpath(id),
                       f'dev.beichen.parity.{main_class}', *map(str, arguments)],
                      log_dir, name, timeout=timeout,
                      env={**os.environ, **env} if env is not None else None)


# ---------------------------------------------------------------------------
# Probe: crates/parity-probe
# ---------------------------------------------------------------------------

def build_probe():
    """Build (incremental) and return the `parity-probe` binary."""
    # The unified runner already built the exact binary for this invocation.
    # Standalone runs and later reproductions must still ask Cargo for freshness.
    if warmed := os.environ.get('PARITY_RUNNER_PROBE'):
        return Path(warmed).resolve(strict=True)
    cargo('build', '-q', '-p', 'parity-probe', env={'BEICHEN_CARGO_SLOTS': os.environ.get('BEICHEN_CARGO_SLOTS', '1')})
    metadata = json.loads(cargo('metadata', '--no-deps', '--format-version', '1').stdout)
    binary = Path(metadata['target_directory']) / 'debug' / ('parity-probe.exe' if os.name == 'nt' else 'parity-probe')
    if not binary.is_file():
        raise SystemExit(f'no probe binary at {binary}')
    return binary


def probe_run(binary, arguments, log_dir, name, timeout=3600, env=None):
    return run_logged([binary, *map(str, arguments)], log_dir, name, timeout=timeout,
                      env={**os.environ, **env} if env is not None else None)


def verify_draw_traces(oracle_trace, probe_trace):
    """Verify two `PARITY_RNG_TRACE`/`BEICHEN_RNG_TRACE` files per stream
    (see `draw_trace_harness`); returns the matched record count and
    raises AssertionError pinpointing the first divergence."""
    return draw_trace_harness.compare_traces(oracle_trace, probe_trace)


# ---------------------------------------------------------------------------
# Diffing
# ---------------------------------------------------------------------------

CASE = re.compile(r'^case (\d+)$', re.MULTILINE)


def split_cases(text):
    """`[lines]` per `case N` block (the first `case N` starts the first block)."""
    out = []
    for block in CASE.split(text)[2::2]:
        out.append(block.strip('\n').splitlines() if block.strip() else [])
    return out


def compare(oracle_out, probe_out, expected_lines=None):
    """Line-for-line compare; returns the matched line count, raising on a diff."""
    left = Path(oracle_out).read_text(encoding='utf-8', errors='replace').splitlines()
    right = Path(probe_out).read_text(encoding='utf-8', errors='replace').splitlines()
    if left == right:
        if expected_lines is not None and len(left) != expected_lines:
            raise AssertionError(f'Incomplete output: {len(left)} of {expected_lines} lines')
        return len(left)
    for index, (a, b) in enumerate(zip(left, right)):
        if a != b:
            raise AssertionError(f'outputs differ at line {index + 1}:\n  oracle {a!r}\n  probe  {b!r}')
    raise AssertionError(f'outputs differ in length: {len(left)} oracle lines, {len(right)} probe lines')


def explain(build, cases, oracle_lines, probe_lines, limit=25):
    """Summarise differing `case N` blocks: the case input and the first diffs."""
    build = Path(build)
    report, count = '', 0
    for index, (a, b) in enumerate(zip(oracle_lines, probe_lines)):
        if a == b:
            continue
        count += 1
        if count > limit:
            continue
        inputs = (build / 'cases.jsonl').read_text(encoding='utf-8').splitlines()
        text = inputs[index][:300] if index < len(inputs) else ''
        diffs = [(x, y) for x, y in zip(a, b) if x != y][:4]
        if len(a) != len(b):
            diffs.append((f'<{len(a)} lines>', f'<{len(b)} lines>'))
        report += f'\n  case {index}: {text!r}\n    differences (oracle, probe): {diffs}'
    return f'\n{count} differing cases.' + report


def differential(name, oracle, probe, build, cases_path, trace=False):
    """Compile the oracle and the probe, run both on one input, diff the outputs.

    With `trace=True`, both runs also write their per-stream RNG draw
    traces (`<build>/oracle-rng.trace` via `PARITY_RNG_TRACE`,
    `<build>/probe-rng.trace` via `BEICHEN_RNG_TRACE`) and the traces
    are verified per stream after the outputs match (a divergence
    raises AssertionError pinpointing the first diverging record).

    Returns `(matched_lines, oracle_cases, probe_cases)`; raises `AssertionError`
    with a per-case summary when the two outputs differ."""
    id = pin.target()
    build = Path(build)
    build.mkdir(parents=True, exist_ok=True)
    compile_oracle(id, [oracle, 'ParityData', 'DrawTrace'])
    fixtures(id)
    binary = build_probe()
    oracle_trace, probe_trace = build / 'oracle-rng.trace', build / 'probe-rng.trace'
    probe_run(binary, [probe, resources(id), cases_path, build / 'probe.txt'], build, 'probe',
              env={'BEICHEN_RNG_TRACE': str(probe_trace)} if trace else None)
    java_run(id, oracle, [resources(id), cases_path, build / 'oracle.txt'], build, 'oracle',
             env={'PARITY_RNG_TRACE': str(oracle_trace)} if trace else None)
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = split_cases(oracle_text), split_cases(probe_text)
    if len(left) != len(right):
        raise AssertionError(f'{len(left)} oracle cases, {len(right)} probe cases')
    matched = compare(build / 'oracle.txt', build / 'probe.txt')
    traced = verify_draw_traces(oracle_trace, probe_trace) if trace else 0
    (build / 'report.json').write_text(json.dumps(dict(
        schema=1, release=id, protocol=pin.pin(id)['protocol'], harness=name,
        cases=len(left), matched_output_lines=matched,
        rng_trace_records=traced, rng_first_divergence=None,
        oracle_cases=sum(1 for case in left if case and case[0].startswith('error')),
        probe_cases=sum(1 for case in right if case and case[0].startswith('error')),
    ), indent=1), encoding='utf-8')
    return matched, left, right
