#!/usr/bin/env python3
"""Unified deterministic runner for the repo's differential workflows.

One scheduler over the four existing oracle workflows, instead of four
hand-driven habits:

* **parity**  — every ``tools/parity/test_*_parity.py`` harness (Java oracle
  vs ``parity-probe``), discovered from the files actually in this directory;
* **lockstep** — ``tools/lockstep/lockstep.js`` frozen-tick entity scenarios;
* **packet**  — ``tools/bots/packet_diff.js``, one job per scenario;
* **save**    — ``tools/save_diff.py`` vanilla -> us -> vanilla round trip;
* **generic** — arbitrary argv jobs from a ``--manifest`` JSON file (bot
  suites, ``class_index.py``, a second checkout's harness, ...).

Determinism contract (what a rerun can rely on):

* The **plan** is a pure function of (repo tree, master seed, options):
  ``run/plan.json`` records every job's exact argv, env overlay, seed,
  resource cost, exclusive keys and isolated build dir *before* anything is
  spawned (``--dry-run`` writes the plan and stops). Reruns reproduce from
  the plan, never from shell history.
* Per-job seeds are derived, not drawn: ``sha256("<master>:<job id>")``,
  so a job's seed is stable across machines and parallel schedules.
* Every job gets its own build/output directory under the run dir and its
  own log. Nothing writes into another job's tree, the shared fixture cache
  aside (warmed once, sequentially, by the preflight — see below).
* ``--pin`` (the default) pins the volatile identities the harnesses
  otherwise mint per run: packet bot names (hence offline UUIDs) derive
  from the seed instead of the wall clock. Lockstep already freezes ticks
  (``tick freeze`` / ``tick step 1``); packet scenarios already pin
  ``advance_time false`` + ``time set 6000`` in their platform setup, and
  ``--packet-freeze`` additionally ``tick freeze``\\ s both servers.
* Artifact comparison (first-divergence extraction, reproduce checks)
  normalizes only actual volatile identities — UUIDs, ISO wall-clock
  timestamps, absolute repo/run paths (either separator, case-insensitive
  for drive-letter roots) and minted bot names — test-only, on copies;
  originals are never rewritten. Bare epoch-looking numbers and lookalike
  words (`Bottle`, `Bottom`, `Both`) are semantic and never folded.

Resource contract: the scheduler is permit-based. A job starts only when
its CPU + RAM permits fit the budget **and** none of its exclusive keys
(shared oracle endpoint, save slot, ...) is held. Parity jobs are
prewarmed once (fixtures + every oracle class + the probe binary) so the
per-harness compile/fixture races in ``oracle_harness`` cannot corrupt a
parallel run. A job that can never fit the budget fails fast in the report
instead of deadlocking the queue.

Failure handling: ``report`` re-renders any finished run from its
artifacts; ``minimize`` shrinks a failing parity run by bisection on
``--count`` (case generation is prefix-stable: case *n* does not depend on
``--count``), a failing lockstep run to its first divergent tick, and a
packet run to its single scenario — re-running the oracle each attempt and
keeping only reductions that still fail. ``reproduce`` prints (or runs)
the exact recorded commands.

RNG traces: ``--rng-trace`` sets ``PARITY_RNG_TRACE`` (Java oracle) and
``BEICHEN_RNG_TRACE`` (probe, ``mc_random::draw_trace``) per job and
reports the first differing draw through ``draw_trace_harness``
(``compare_traces`` — the one trace parser; this runner imports it when
present and never maintains a second one). Harnesses may equally set the
same env vars themselves via ``oracle_harness.differential(..., trace=True)``;
traces are located under the job build dir either way. Only the
block-update oracle wraps its level random in a trace source today; the
probe side honours the env var for every mode that draws through
``mc_random``.

Exit codes: ``run``/``report`` 0 = all pass, 1 = a job diverged/failed;
``minimize`` 0 = a reduced reproducer still fails; 2 = usage / no plan.
"""
import argparse
import ast
import ctypes
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import time
from pathlib import Path

from draw_trace_harness import compare_traces

ROOT = Path(__file__).resolve().parents[2]
PARITY_DIR = ROOT / 'tools' / 'parity'
LOCKSTEP_JS = ROOT / 'tools' / 'lockstep' / 'lockstep.js'
PACKET_DIFF_JS = ROOT / 'tools' / 'bots' / 'packet_diff.js'
SAVE_DIFF_PY = ROOT / 'tools' / 'save_diff.py'
SCHEMA = 1

UUID_RE = re.compile(r'\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b')
ISO_TS_RE = re.compile(r'\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b')
# Minted bot names only, in the shapes the drivers actually mint:
# `Pd<digit>...` (packet_diff), `LsKeep<alnum>` (lockstep), `BEICHEN<digit>...`,
# `Bot` + uppercase/digit suffix (`BotBlocksA`, `Bot1`). The previous bare
# `Bot` prefix also folded the English words Bottle/Bottom/Both (and the
# bare-epoch fold below folded semantic integers that merely look like
# epoch seconds) — both masked real divergences, so both are gone.
BOT_RE = re.compile(
    r'\b(?:Pd\d[A-Za-z0-9_]*|LsKeep[A-Za-z0-9_]*|BEICHEN\d[A-Za-z0-9_]*'
    r'|Bot(?:[A-Z][A-Za-z0-9_]*|\d[A-Za-z0-9_]*))\b')
CASE_RE = re.compile(r'^case (\d+)$', re.MULTILINE)


# ---------------------------------------------------------------------------
# Deterministic helpers
# ---------------------------------------------------------------------------

def derive_seed(master_seed, job_id):
    """The stable per-job seed: sha256 of ``"<master>:<job id>"``, < 2**63."""
    digest = hashlib.sha256(f'{int(master_seed)}:{job_id}'.encode('utf-8')).digest()
    return int.from_bytes(digest[:8], 'big') & (2**63 - 1)


def _root_regex(root):
    """Regex matching `root` spelled with either separator (and, for a
    drive-letter root, either case), refusing to match a longer sibling
    component (`wt2` when the root ends in `wt`). `None` for an empty or
    separator-only root, which must never be folded."""
    raw = str(root)
    parts = [part for part in re.split(r'[/\\]+', raw) if part and part != '.']
    if not parts:
        return None
    body = r'[/\\]+'.join(re.escape(part) for part in parts)
    prefix = r'[/\\]*' if raw[:1] in ('/', '\\') else ''
    drive = len(parts[0]) == 2 and parts[0][1] == ':' and parts[0][0].isalpha()
    flags = re.IGNORECASE if drive else 0
    return re.compile(r'(?<![A-Za-z0-9_-])' + prefix + body + r'(?![A-Za-z0-9_.-])', flags)


def normalize_text(text, root=None):
    """Fold volatile identities in *copies* of artifacts to stable aliases.

    Distinct UUIDs map to ``u1, u2, ...`` in first-appearance order (the
    same convention as ``tools/bots/lib/packets.js``), ISO wall-clock
    timestamps to ``<ts>``, the repo/run roots to ``<root>``, and
    harness-minted bot names to ``<bot>``. Two runs of the same behaviour
    with different ids/times/paths normalize equal; different behaviour
    does not. Only actual volatile identities fold: bare epoch-looking
    integers and bot-prefix lookalike words are semantic values and are
    left untouched, as is every other number and word.
    """
    aliases = {}

    def uuid_sub(match):
        key = match.group(0).lower()
        if key not in aliases:
            aliases[key] = f'u{len(aliases) + 1}'
        return aliases[key]

    text = UUID_RE.sub(uuid_sub, text)
    text = ISO_TS_RE.sub('<ts>', text)
    text = BOT_RE.sub('<bot>', text)
    if root:
        pattern = _root_regex(root)
        if pattern is not None:
            text = pattern.sub('<root>', text)
            # Fold the separator right after the root so a backslash path
            # and its slash spelling of the same artifact compare equal.
            text = re.sub(r'(<root>)[/\\]', r'\1/', text)
    return text


def split_cases(text):
    """``[lines]`` per ``case N`` block — same shape as ``oracle_harness.split_cases``."""
    return [block.strip('\n').splitlines() if block.strip() else []
            for block in CASE_RE.split(text)[2::2]]


def first_case_divergence(oracle_cases, probe_cases, root=None):
    """First differing case/line between two case-block lists, or None."""
    for index, (a, b) in enumerate(zip(oracle_cases, probe_cases)):
        # Alias identities across a case, not independently on each line.
        na = normalize_text('\n'.join(a), root).split('\n') if a else []
        nb = normalize_text('\n'.join(b), root).split('\n') if b else []
        if na == nb:
            continue
        for line_no, (x, y) in enumerate(zip(na, nb)):
            if x != y:
                return {'index': index, 'line': line_no + 1, 'oracle': x, 'probe': y}
        return {'index': index, 'line': None,
                'oracle': f'<{len(a)} lines>', 'probe': f'<{len(b)} lines>'}
    if len(oracle_cases) != len(probe_cases):
        return {'index': min(len(oracle_cases), len(probe_cases)), 'line': None,
                'oracle': f'<{len(oracle_cases)} cases>', 'probe': f'<{len(probe_cases)} cases>'}
    return None


def compare_rng_traces(oracle_path, probe_path):
    """Report the first differing draw using the oracle's stream semantics."""
    if not (Path(oracle_path).is_file() and Path(probe_path).is_file()):
        return None
    paths = {'oracle_trace': str(oracle_path), 'probe_trace': str(probe_path)}
    try:
        matched = compare_traces(oracle_path, probe_path)
    except AssertionError as exc:
        return {**paths, 'identical': False, 'detail': _truncate(str(exc), 600)}
    except (OSError, ValueError) as exc:
        return {**paths, 'identical': None, 'unreadable': _truncate(str(exc), 300)}
    return {**paths, 'identical': True, 'matched_lines': matched}


def bisect_min_count(fails, hi, max_attempts=40):
    """Smallest ``c`` in ``[1, hi]`` with ``fails(c)``, by bisection.

    ``fails`` must be monotone (prefix property). One verification of
    ``hi`` itself is spent first (memoized), so a stale artifact or a
    non-monotone generator reports ``verified=False`` and falls back to
    ``hi`` instead of inventing a reduction. Returns
    ``(count, verified, attempts)`` where attempts lists every tried count.
    """
    cache = {}
    attempts = []

    def probe(count):
        if count not in cache:
            cache[count] = bool(fails(count))
            attempts.append(count)
        return cache[count]

    if len(attempts) >= max_attempts or not probe(hi):
        return hi, False, attempts
    lo = 1
    hi_failing = hi
    while lo < hi_failing and len(attempts) < max_attempts:
        mid = (lo + hi_failing) // 2
        if probe(mid):
            hi_failing = mid
        else:
            lo = mid + 1
    return hi_failing, True, attempts


def total_ram_mib():
    """Total physical RAM in MiB, best effort per platform (None if unknown)."""
    try:
        if sys.platform == 'win32':
            class MEMORYSTATUSEX(ctypes.Structure):
                _fields_ = [('dwLength', ctypes.c_ulong), ('dwMemoryLoad', ctypes.c_ulong),
                            ('ullTotalPhys', ctypes.c_ulonglong), ('ullAvailPhys', ctypes.c_ulonglong),
                            ('ullTotalPageFile', ctypes.c_ulonglong), ('ullAvailPageFile', ctypes.c_ulonglong),
                            ('ullTotalVirtual', ctypes.c_ulonglong), ('ullAvailVirtual', ctypes.c_ulonglong),
                            ('ullAvailExtendedVirtual', ctypes.c_ulonglong)]
            stat = MEMORYSTATUSEX()
            stat.dwLength = ctypes.sizeof(MEMORYSTATUSEX)
            if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(stat)):
                return int(stat.ullTotalPhys // (1024 * 1024))
        elif sys.platform.startswith('linux'):
            for line in Path('/proc/meminfo').read_text().splitlines():
                if line.startswith('MemTotal:'):
                    return int(line.split()[1]) // 1024
        elif sys.platform == 'darwin':
            out = subprocess.run(['sysctl', '-n', 'hw.memsize'], capture_output=True, text=True, timeout=10)
            if out.returncode == 0:
                return int(out.stdout.strip()) // (1024 * 1024)
    except Exception:
        return None
    return None


def detect_budgets(cpu_flag=None, ram_flag=None, jobs_flag=None):
    """``(cpu_budget, ram_mib_budget, max_parallel)`` — flags win, else host-derived."""
    cpus = os.cpu_count() or 1
    cpu_budget = cpu_flag or max(1, cpus - 1) if cpus > 1 else 1
    ram_total = total_ram_mib()
    ram_budget = ram_flag or (int(ram_total * 0.7) if ram_total else 8192)
    max_parallel = jobs_flag or cpu_budget
    return cpu_budget, ram_budget, max_parallel


# ---------------------------------------------------------------------------
# Discovery of the real workflows
# ---------------------------------------------------------------------------

def _add_argument_options(tree):
    """``{option: default-or-None}`` from every ``add_argument`` in an AST."""
    options = {}
    for node in ast.walk(tree):
        if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and node.func.attr == 'add_argument' and node.args
                and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str)):
            continue
        default = None
        for keyword in node.keywords:
            if keyword.arg == 'default' and isinstance(keyword.value, ast.Constant):
                default = keyword.value.value
        options[node.args[0].value] = default
    return options


def _declared_parity_shards(tree):
    """The harness's module-level ``PARITY_SHARDS = <positive int>``, if any.

    Only a static top-level int counts: a shard-aware harness must slice
    its case list with ``parity_shard.shard`` under runner-set
    ``PARITY_SHARD=i/n`` env, and the runner emits exactly n jobs for it.
    """
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets, value = node.targets, node.value
        elif isinstance(node, ast.AnnAssign) and node.value is not None:
            targets, value = [node.target], node.value
        else:
            continue
        if not any(isinstance(t, ast.Name) and t.id == 'PARITY_SHARDS' for t in targets):
            continue
        if (isinstance(value, ast.Constant) and isinstance(value.value, int)
                and not isinstance(value.value, bool) and value.value > 0):
            return value.value
        return None
    return None


def discover_harnesses(parity_dir=PARITY_DIR):
    """Every real parity harness in ``tools/parity`` with the flags it accepts.

    Harnesses built on ``block_update_harness.argument_parser`` inherit
    ``--count/--seed/--only/--build/--show/--ignore/--chunk`` from there;
    the rest declare their own (``--work-dir`` is command-parse's build
    flag). Detection is by AST + the shared-parser call, never by running
    a harness (``--help`` would boot factories in some of them).
    """
    harnesses = []
    for path in sorted(Path(parity_dir).glob('test_*_parity.py')):
        source = path.read_text(encoding='utf-8', errors='replace')
        options = _add_argument_options(ast.parse(source, filename=str(path)))
        shared = 'argument_parser(' in source
        if shared:
            options.setdefault('--count', 4000)
            options.setdefault('--seed', 1)
            options.setdefault('--only', None)
            options.setdefault('--build', None)
            options.setdefault('--chunk', 1000)
            options.setdefault('--trace-rng', None)
        name = path.stem[len('test_'):-len('_parity')]
        harnesses.append({
            'name': name,
            'path': path,
            'options': options,
            'declared_shards': _declared_parity_shards(ast.parse(source, filename=str(path))),
            'supports_seed': '--seed' in options,
            'supports_count': '--count' in options,
            'supports_only': '--only' in options,
            'build_flag': '--build' if '--build' in options else ('--work-dir' if '--work-dir' in options else None),
            'default_count': options.get('--count'),
            'default_seed': options.get('--seed'),
        })
    return harnesses


def lockstep_scenarios(scenario_dir=None):
    """Lockstep scenario names: top-level ``scenarios/*.json`` (known_gaps excluded, as in lockstep.js `all`)."""
    directory = Path(scenario_dir or (ROOT / 'tools' / 'lockstep' / 'scenarios'))
    return sorted(p.stem for p in directory.glob('*.json'))


def _packet_scenarios_from_source(source):
    start = source.find('const SCENARIOS')
    if start < 0:
        return []
    names = []
    for line in source[start:].splitlines()[1:]:
        if line.startswith('};'):
            break
        # Scenario keys are bare or quoted (`'trial-omen': {`).
        match = re.match(r"^'?([A-Za-z0-9_-]+)'?\s*:\s*\{", line.strip())
        if match:
            names.append(match.group(1))
    return names


def packet_scenarios(root=ROOT, node=None, timeout=60):
    """Packet scenario names, via ``packet_diff.js --list`` when node can load it.

    Falls back to parsing the ``SCENARIOS`` table in source when the bot
    stack is not installed on this host (``node_modules`` absent) — the
    names are the same table either way. Returns ``(names, method)``.
    """
    node = node or shutil.which('node')
    if node:
        try:
            done = subprocess.run([node, str(ROOT / 'tools' / 'bots' / 'packet_diff.js'), '--list'],
                                  cwd=str(root), capture_output=True, text=True, timeout=timeout)
            names = [line.strip() for line in done.stdout.splitlines()
                     if re.fullmatch(r'[A-Za-z0-9_-]+', line.strip())]
            if done.returncode == 0 and names:
                return names, 'packet_diff --list'
        except Exception:
            pass
    source = (root / 'tools' / 'bots' / 'packet_diff.js').read_text(encoding='utf-8', errors='replace')
    names = _packet_scenarios_from_source(source)
    if not names:
        raise SystemExit('no packet scenarios found (packet_diff --list failed and SCENARIOS parse found none)')
    return names, 'source-parse'


# ---------------------------------------------------------------------------
# Plan construction
# ---------------------------------------------------------------------------

def _job(job_id, kind, argv, build_dir, *, cpu=2, ram_mib=3072, exclusive=(), timeout=3600,
         env=None, meta=None, artifacts=()):
    argv = [str(a) for a in argv]
    return {
        'id': job_id,
        'kind': kind,
        'argv': argv,
        'cwd': str(ROOT),
        'env': dict(env or {}),
        'cpu': int(cpu),
        'ram_mib': int(ram_mib),
        'exclusive': sorted(set(exclusive)),
        'timeout': int(timeout),
        'build_dir': str(build_dir),
        'log': None,  # set by build_plan once the run dir is fixed
        'artifacts': [str(a) for a in artifacts],
        'meta': dict(meta or {}),
        'reproduce': shlex.join(argv),
    }


def _matches(only_filters, name):
    return not only_filters or any(fragment in name for fragment in only_filters)


def _shard_counts(count, shards):
    base, rem = divmod(int(count), int(shards))
    return [base + (1 if i < rem else 0) for i in range(int(shards))]


def build_plan(*, run_dir, master_seed=1, kinds=('parity',), only=(), count=None, shards=1,
               ticks=None, ours=None, oracle=None, packet_ours=None, packet_oracle=None,
               packet_scenarios_arg=None, lockstep_scenarios_arg=None, save_source=None,
               save_slot_base=6, save_oracle_port=25580, pin=True, packet_freeze=False,
               rng_trace=False, timeout=None, parity_args=(), manifest_jobs=(),
               cpu_budget=None, ram_budget=None, max_parallel=None, root=ROOT):
    """The deterministic plan: jobs, seeds, budgets, isolation dirs. Pure — spawns nothing."""
    run_dir = Path(run_dir)
    warnings = []
    jobs = []
    node = shutil.which('node') or 'node'

    def timed(default):
        return int(timeout) if timeout else default

    def env_for(job_id, build_dir):
        env = {
            'PYTHONHASHSEED': '0',
            'BEICHEN_DIFF_SEED': str(derive_seed(master_seed, job_id)),
            'BEICHEN_DIFF_MASTER_SEED': str(master_seed),
            'BEICHEN_DIFF_RUN_DIR': str(run_dir),
        }
        if rng_trace:
            env['PARITY_RNG_TRACE'] = str(Path(build_dir) / 'rng-oracle.txt')
            env['BEICHEN_RNG_TRACE'] = str(Path(build_dir) / 'rng-probe.txt')
        return env

    if 'parity' in kinds:
        for harness in discover_harnesses(root / 'tools' / 'parity'):
            if not _matches(only, harness['name']):
                continue
            effective = int(count) if (count is not None and harness['supports_count']) else harness['default_count']
            declared = harness.get('declared_shards')
            # Exactly one sharding mechanism per harness, so every case row
            # is covered exactly once across the plan:
            # - shard-aware (PARITY_SHARDS) non-count harnesses: `declared`
            #   jobs, each with PARITY_SHARD=i/declared slicing its fixed
            #   case list (named cases included) inside the harness.
            # - `--count` harnesses: seeded count slices below, and NO
            #   PARITY_SHARD env — a shard-aware count harness slicing again
            #   under the env would double-slice and drop rows. An explicit
            #   --count 0 is one named-cases-only job, still with no env;
            #   zero-width slices (shards > count) emit no job at all,
            #   since a --count 0 run would only re-emit the named cases.
            # - anything else: one full job; --shards cannot partition it.
            if declared and not harness['supports_count']:
                if shards > 1 and shards != declared:
                    warnings.append(
                        f"{harness['name']}: --shards {shards} ignored; "
                        f"PARITY_SHARDS={declared} governs this shard-aware harness")
                shard_specs = [(f"parity:{harness['name']}#{i + 1}/{declared}", None, f"{i + 1}/{declared}")
                               for i in range(declared)]
            elif harness['supports_count']:
                if declared:
                    warnings.append(
                        f"{harness['name']}: PARITY_SHARDS={declared} ignored for a --count harness; "
                        "count slices partition its cases (no PARITY_SHARD env is set)")
                if shards <= 1 or not effective:
                    shard_specs = [(f"parity:{harness['name']}", effective, None)]
                else:
                    shard_specs = [(f"parity:{harness['name']}#{i + 1}/{shards}", c, None)
                                   for i, c in enumerate(_shard_counts(effective, shards)) if c > 0]
            else:
                if shards > 1:
                    warnings.append(
                        f"{harness['name']}: --shards ignored (no --count and no PARITY_SHARDS declaration)")
                shard_specs = [(f"parity:{harness['name']}", effective, None)]
            for job_id, job_count, shard_env in shard_specs:
                seed = derive_seed(master_seed, job_id)
                build_dir = run_dir / 'build' / job_id.replace('/', '_').replace(':', '_')
                argv = [sys.executable, str(harness['path'])]
                if harness['supports_seed']:
                    argv += ['--seed', str(seed)]
                if harness['supports_count'] and job_count is not None:
                    argv += ['--count', str(job_count)]
                if harness['build_flag']:
                    argv += [harness['build_flag'], str(build_dir)]
                if ticks is not None and '--ticks' in harness['options']:
                    argv += ['--ticks', str(int(ticks))]
                # --trace-rng (shared-parser harnesses): the harness itself
                # verifies per-stream draws via draw_trace_harness and
                # records rng_trace_divergences; the env vars above cover
                # harnesses that read them directly. One mechanism, no
                # second parser on either side.
                if rng_trace and '--trace-rng' in harness['options']:
                    argv += ['--trace-rng']
                argv += [str(a) for a in parity_args]
                env = env_for(job_id, build_dir)
                if shard_env is not None:
                    env['PARITY_SHARD'] = shard_env
                jobs.append(_job(
                    job_id, 'parity', argv, build_dir, cpu=2, ram_mib=3072, timeout=timed(3600),
                    env=env, artifacts=[build_dir / 'differences.json', build_dir / 'report.json'],
                    meta={'harness': harness['name'], 'seed': seed, 'count': job_count,
                          'parity_shard': shard_env, 'declared_shards': declared,
                          'build_flag': harness['build_flag'], 'supports_count': harness['supports_count'],
                          'supports_seed': harness['supports_seed'],
                          'ticks': int(ticks) if (ticks is not None and '--ticks' in harness['options']) else None}))

    if 'lockstep' in kinds:
        names = lockstep_scenarios_arg or lockstep_scenarios(root / 'tools' / 'lockstep' / 'scenarios')
        if names == ['all']:
            names = lockstep_scenarios(root / 'tools' / 'lockstep' / 'scenarios')
        for name in names:
            if not _matches(only, name):
                continue
            job_id = f'lockstep:{name}'
            seed = derive_seed(master_seed, job_id)
            build_dir = run_dir / 'lockstep' / name
            isolated = name.startswith('smp_') and not ours and not oracle
            argv = ([sys.executable, str(root / 'tools' / 'smp' / 'lab.py'), 'pair']
                    if isolated else [node, str(LOCKSTEP_JS)])
            if ours:
                argv += ['--ours', ours]
            if oracle:
                argv += ['--oracle', oracle]
            if pin:
                argv += ['--seed', str(seed)]
            if ticks is not None:
                argv += ['--ticks', str(int(ticks))]
            argv += ['--out-dir', str(build_dir), name]
            jobs.append(_job(
                job_id, 'lockstep', argv, build_dir, cpu=4 if isolated else 2,
                ram_mib=5120 if isolated else 2048, timeout=timed(1800),
                env=env_for(job_id, build_dir),
                exclusive=() if isolated else (f'lockstep-endpoints:{ours or ""}|{oracle or ""}',),
                artifacts=[build_dir / f'{name}.json'],
                meta={'scenario': name, 'seed': seed if pin else None, 'ticks': int(ticks) if ticks else None}))

    if 'packet' in kinds:
        if packet_scenarios_arg:
            names, method = list(packet_scenarios_arg), 'explicit'
        else:
            names, method = packet_scenarios(root, node=node)
        for name in names:
            if not _matches(only, name):
                continue
            job_id = f'packet:{name}'
            seed = derive_seed(master_seed, job_id)
            build_dir = run_dir / 'packet' / name
            argv = [node, str(PACKET_DIFF_JS)]
            if packet_oracle:
                argv += ['--oracle', packet_oracle]
            if packet_ours:
                argv += ['--ours', packet_ours]
            if pin:
                argv += ['--pin', '--seed', str(seed)]
            if packet_freeze:
                argv += ['--freeze']
            argv += ['--json', str(build_dir / 'report.json'), name]
            jobs.append(_job(
                job_id, 'packet', argv, build_dir, cpu=2, ram_mib=2048, timeout=timed(1800),
                env=env_for(job_id, build_dir),
                exclusive=(f'packet-endpoints:{packet_oracle or ""}|{packet_ours or ""}',),
                artifacts=[build_dir / 'report.json'],
                meta={'scenario': name, 'seed': seed if pin else None, 'discovery': method,
                      'frozen_ticks': bool(packet_freeze)}))

    if 'save' in kinds:
        job_id = 'save:roundtrip'
        if _matches(only, 'save') or _matches(only, job_id):
            build_dir = run_dir / 'save' / 'roundtrip'
            scratch = build_dir / 'scratch'
            report = build_dir / 'report.json'
            argv = [sys.executable, str(SAVE_DIFF_PY),
                    '--source', save_source or 'run/worlds/oracle-copy',
                    '--slot', str(int(save_slot_base)),
                    '--scratch', str(scratch), '--json', str(report),
                    '--oracle-port', str(int(save_oracle_port))]
            jobs.append(_job(
                job_id, 'save', argv, build_dir, cpu=4, ram_mib=4096, timeout=timed(1800),
                env=env_for(job_id, build_dir),
                exclusive=('save-world', f'save-slot:{int(save_slot_base)}', f'save-oracle:{int(save_oracle_port)}'),
                artifacts=[report],
                meta={'source': save_source or 'run/worlds/oracle-copy', 'slot': int(save_slot_base)}))

    for entry in manifest_jobs:
        if not isinstance(entry, dict) or 'cmd' not in entry:
            raise SystemExit(f'manifest job needs a cmd: {entry!r}')
        job_id = str(entry.get('id') or entry.get('name') or f"generic:{len(jobs)}")
        if not _matches(only, job_id):
            continue
        seed = derive_seed(master_seed, job_id)
        build_dir = run_dir / 'generic' / job_id.replace('/', '_').replace(':', '_')
        mapping = {'seed': str(seed), 'build': str(build_dir), 'run': str(run_dir), 'id': job_id}
        def sub(value):
            if isinstance(value, str):
                for key, repl in mapping.items():
                    value = value.replace('{' + key + '}', repl)
                return value
            return value
        argv = [sub(a) for a in entry['cmd']]
        env = env_for(job_id, build_dir)
        env.update({str(k): sub(str(v)) for k, v in (entry.get('env') or {}).items()})
        jobs.append(_job(
            job_id, str(entry.get('kind') or 'generic'), argv, build_dir,
            cpu=int(entry.get('cpu', 2)), ram_mib=int(entry.get('ram_mib', 3072)),
            exclusive=tuple(entry.get('exclusive') or ()), timeout=int(entry.get('timeout') or timed(3600)),
            env=env, meta={'seed': seed, 'minimize_arg': entry.get('minimize_arg'),
                           'manifest': True},
            artifacts=[sub(a) for a in (entry.get('artifacts') or [])]))

    logs_dir = run_dir / 'logs'
    seen = set()
    for job in jobs:
        if job['id'] in seen:
            raise SystemExit(f'duplicate job id in plan: {job["id"]}')
        seen.add(job['id'])
        job['log'] = str(logs_dir / f"{job['id'].replace('/', '_').replace(':', '_')}.log")

    cpu_b, ram_b, max_par = (cpu_budget, ram_budget, max_parallel)
    if cpu_b is None or ram_b is None or max_par is None:
        detected = detect_budgets(cpu_b, ram_b, max_par)
        cpu_b = cpu_b if cpu_b is not None else detected[0]
        ram_b = ram_b if ram_b is not None else detected[1]
        max_par = max_par if max_par is not None else detected[2]

    return {
        'schema': SCHEMA,
        'master_seed': int(master_seed),
        'pin': bool(pin),
        'rng_trace': bool(rng_trace),
        'budgets': {'cpu': int(cpu_b), 'ram_mib': int(ram_b), 'max_parallel': int(max_par)},
        'warnings': warnings,
        'jobs': jobs,
    }


# ---------------------------------------------------------------------------
# First divergence from artifacts (best effort, never fatal)
# ---------------------------------------------------------------------------

def _truncate(value, limit=400):
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, default=str)
    return text[:limit]


def first_divergence(job, root=ROOT):
    """Best-effort first divergence for a finished job, from its own artifacts."""
    build = Path(job['build_dir'])
    kind = job['kind']
    try:
        if kind == 'parity':
            differences = build / 'differences.json'
            if differences.is_file():
                data = json.loads(differences.read_text(encoding='utf-8', errors='replace'))
                for block, entries in (data.get('blocks') or {}).items():
                    if entries:
                        case, oracle_lines, probe_lines = entries[0]
                        div = first_case_divergence([oracle_lines], [probe_lines], root)
                        return {'kind': 'parity', 'group': block, 'case': _truncate(case, 600),
                                'oracle': _truncate((div or {}).get('oracle') if div else ''),
                                'probe': _truncate((div or {}).get('probe') if div else ''),
                                'line': (div or {}).get('line')}
                if data.get('rng_trace_divergences'):
                    # Outputs matched; the draws did not (draw_trace_harness
                    # pinpoint, recorded by the harness itself).
                    return {'kind': 'parity-rng', 'divergence': data['rng_trace_divergences'][0]}
            for oracle_txt in sorted(build.rglob('oracle.txt')):
                probe_txt = oracle_txt.with_name('probe.txt')
                if probe_txt.is_file():
                    div = first_case_divergence(split_cases(oracle_txt.read_text(encoding='utf-8', errors='replace')),
                                                split_cases(probe_txt.read_text(encoding='utf-8', errors='replace')), root)
                    if div:
                        return {'kind': 'parity', 'artifact': str(oracle_txt), **div}
            return None
        if kind == 'lockstep':
            result_file = build / f"{job['meta'].get('scenario', '')}.json"
            if result_file.is_file():
                data = json.loads(result_file.read_text(encoding='utf-8', errors='replace'))
                if data.get('divergence'):
                    return {'kind': 'lockstep', **data['divergence']}
            return None
        if kind == 'packet':
            report_file = build / 'report.json'
            if report_file.is_file():
                data = json.loads(report_file.read_text(encoding='utf-8', errors='replace'))
                for scenario in data.get('scenarios') or []:
                    if scenario.get('firstDivergence') is not None:
                        return {'kind': 'packet', 'scenario': scenario.get('scenario'),
                                'divergence': scenario.get('firstDivergence')}
                    if scenario.get('diffs'):
                        return {'kind': 'packet', 'scenario': scenario.get('scenario'),
                                'divergence': scenario['diffs'][0]}
                    if scenario.get('error'):
                        return {'kind': 'packet', 'scenario': scenario.get('scenario'),
                                'divergence': {'error': scenario['error']}}
            return None
        if kind == 'save':
            report_file = build / 'report.json'
            if report_file.is_file():
                data = json.loads(report_file.read_text(encoding='utf-8', errors='replace'))
                if data.get('entries'):
                    return {'kind': 'save', 'divergence': data['entries'][0]}
            return None
    except Exception as exc:  # artifacts are evidence, not control flow
        return {'kind': kind, 'unreadable': str(exc)}
    return None


def rng_divergence(job):
    """Locate a job's RNG traces (runner-set env or harness-set via differential(trace=True))."""
    build = Path(job['build_dir'])
    env = job.get('env') or {}
    oracle_trace = env.get('PARITY_RNG_TRACE') or str(build / 'rng-oracle.txt')
    probe_trace = env.get('BEICHEN_RNG_TRACE') or str(build / 'rng-probe.txt')
    direct = compare_rng_traces(oracle_trace, probe_trace)
    if direct is not None:
        return direct
    # Pair by round, not by independently sorted filenames: a missing
    # probe must not cause comparison against the next round's probe.
    total = 0
    last = None
    for folder in sorted(build.glob('round-*'), key=lambda p: (len(p.name), p.name)):
        oracle, probe = folder / 'oracle-rng.trace', folder / 'probe-rng.trace'
        if not (oracle.is_file() or probe.is_file()):
            continue
        last = compare_rng_traces(oracle, probe)
        if last is None:
            return {'identical': None, 'unreadable': f'incomplete RNG trace pair in {folder}'}
        if not last['identical']:
            return last
        total += last['matched_lines']
    return {'identical': True, 'matched_lines': total} if last is not None else None


# ---------------------------------------------------------------------------
# Scheduler
# ---------------------------------------------------------------------------

def _kill_tree(proc):
    if sys.platform == 'win32':
        subprocess.run(['taskkill', '/PID', str(proc.pid), '/T', '/F'],
                       capture_output=True, timeout=30)
    else:
        try:
            os.killpg(os.getpgid(proc.pid), 9)
        except Exception:
            proc.kill()


def _spawn(job, run_dir, *, warmed_probe=None):
    Path(job['build_dir']).mkdir(parents=True, exist_ok=True)
    Path(job['log']).parent.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    for key in ('PARITY_SHARD', 'PARITY_RNG_TRACE', 'BEICHEN_RNG_TRACE'):
        env.pop(key, None)
    env.update(job['env'])
    env.pop('PARITY_RUNNER_PROBE', None)
    if warmed_probe and job['kind'] == 'parity':
        env['PARITY_RUNNER_PROBE'] = warmed_probe
    log_file = open(job['log'], 'w', encoding='utf-8')
    try:
        proc = subprocess.Popen(job['argv'], cwd=job['cwd'], env=env,
                                stdout=log_file, stderr=subprocess.STDOUT,
                                start_new_session=(sys.platform != 'win32'))
    except Exception:
        log_file.close()
        raise
    return proc, log_file


def run_plan(plan, run_dir, *, poll_s=0.1, preflight_status='ok', fail_fast=False, warmed_probe=None):
    """Execute a plan under its permits. Returns the report dict (also written)."""
    run_dir = Path(run_dir)
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / 'plan.json').write_text(json.dumps(plan, indent=1, ensure_ascii=False), encoding='utf-8')
    budgets = plan['budgets']
    results = {}
    pending = []
    for job in plan['jobs']:
        if preflight_status != 'ok' and job['kind'] == 'parity':
            results[job['id']] = _result(job, 'skipped', None, 0.0, note=f'preflight failed: {preflight_status}')
            continue
        if job['cpu'] > budgets['cpu'] or job['ram_mib'] > budgets['ram_mib']:
            results[job['id']] = _result(job, 'error', None, 0.0,
                                         note=f"job needs cpu={job['cpu']} ram_mib={job['ram_mib']}, budget is "
                                              f"cpu={budgets['cpu']} ram_mib={budgets['ram_mib']}")
            continue
        pending.append(job)

    running = {}  # pid -> (job, proc, log_file, started_monotonic, started_wall)
    used_cpu = used_ram = 0
    held = set()
    tripped = [None]  # first failing job id under --fail-fast

    def fits(job):
        if len(running) >= budgets['max_parallel']:
            return False
        if used_cpu + job['cpu'] > budgets['cpu'] or used_ram + job['ram_mib'] > budgets['ram_mib']:
            return False
        return not (set(job['exclusive']) & held)

    while pending or running:
        progressed = True
        while progressed:
            progressed = False
            for job in list(pending):
                if not tripped[0] and fits(job):
                    proc, log_file = _spawn(job, run_dir, warmed_probe=warmed_probe)
                    running[proc.pid] = (job, proc, log_file, time.monotonic(), time.time())
                    used_cpu += job['cpu']
                    used_ram += job['ram_mib']
                    held.update(job['exclusive'])
                    pending.remove(job)
                    progressed = True
        if not running:
            if pending:  # permits fit individually but a key is held forever — cannot happen; fail loud
                for job in pending:
                    results[job['id']] = _result(job, 'error', None, 0.0, note='scheduler deadlock: permits never freed')
                pending = []
            break
        time.sleep(poll_s)
        for pid, (job, proc, log_file, started_mono, started_wall) in list(running.items()):
            returncode = proc.poll()
            timed_out = returncode is None and (time.monotonic() - started_mono) > job['timeout']
            if timed_out:
                _kill_tree(proc)
                returncode = proc.wait()
            if returncode is not None:
                log_file.close()
                used_cpu -= job['cpu']
                used_ram -= job['ram_mib']
                for key in job['exclusive']:
                    held.discard(key)
                del running[pid]
                if timed_out:
                    results[job['id']] = _result(job, 'timeout', returncode, time.time() - started_wall,
                                                  note=f"exceeded {job['timeout']}s timeout")
                else:
                    results[job['id']] = _result(job, 'pass' if returncode == 0 else 'fail', returncode,
                                                  time.time() - started_wall)
                if fail_fast and results[job['id']]['status'] != 'pass' and not tripped[0]:
                    tripped[0] = job['id']
                    for waiting in pending:
                        results[waiting['id']] = _result(waiting, 'skipped', None, 0.0,
                                                          note=f'fail-fast after {job["id"]}')
                    pending = []

    report = _assemble_report(plan, results)
    (run_dir / 'report.json').write_text(json.dumps(report, indent=1, ensure_ascii=False), encoding='utf-8')
    return report


def _result(job, status, exit_code, seconds, note=None):
    result = {
        'id': job['id'], 'kind': job['kind'], 'status': status, 'exit_code': exit_code,
        'seconds': round(float(seconds), 3), 'reproduce': job['reproduce'],
        'meta': job['meta'], 'log': job['log'],
        'artifacts': [a for a in job['artifacts'] if Path(a).is_file()],
    }
    if note:
        result['note'] = note
    if status in ('pass', 'fail'):
        div = first_divergence(job)
        if job['kind'] == 'lockstep' and status == 'fail' and (exit_code != 1 or div is None):
            # A failed reference, boot or transport is not a gameplay mismatch.
            status = result['status'] = 'error'
            result['note'] = 'lockstep did not complete a valid comparison'
        elif div is not None:
            result['first_divergence'] = div
        rng = rng_divergence(job)
        if rng is not None:
            result['rng_first_divergence'] = rng
            if not rng['identical'] and status == 'pass':
                status = result['status'] = 'fail' if rng['identical'] is False else 'error'
    tail_path = Path(job['log'])
    if tail_path.is_file() and status != 'pass':
        result['log_tail'] = normalize_text(tail_path.read_text(encoding='utf-8', errors='replace')[-2000:], ROOT) \
            if status != 'pass' else ''
    return result


def _assemble_report(plan, results):
    ordered = [results[job['id']] for job in plan['jobs'] if job['id'] in results]
    summary = {'total': len(ordered)}
    for status in ('pass', 'fail', 'error', 'timeout', 'skipped'):
        summary[status] = sum(1 for r in ordered if r['status'] == status)
    return {
        'schema': SCHEMA,
        'master_seed': plan['master_seed'],
        'pin': plan['pin'],
        'rng_trace': plan['rng_trace'],
        'budgets': plan['budgets'],
        'warnings': plan['warnings'],
        'summary': summary,
        'jobs': ordered,
    }


def _preflight_oracle_names(parity_dir=PARITY_DIR):
    """Every oracle class the preflight must warm before jobs spawn.

    All ``Vanilla*``/``Parity*`` classes plus ``DrawTrace``: traced
    differentials compile it (`oracle_harness.differential(...,
    trace=True)`), and omitting it from the warm-up let the first traced
    jobs race each other's `javac` on the shared class cache — the one
    writer the sequential preflight existed to prevent.
    """
    java_dir = Path(parity_dir) / 'java' / 'dev' / 'beichen' / 'parity'
    return sorted(p.stem for p in java_dir.glob('*.java')
                  if p.stem.startswith(('Vanilla', 'Parity')) or p.stem == 'DrawTrace')


def run_preflight(run_dir, timeout=1800):
    """Warm the shared caches once, sequentially: fixtures, every oracle, the probe.

    Returns ``'ok'`` or a failure note. Only meaningful when parity jobs
    are selected; the child inherits the stamp logic of ``oracle_harness``
    so warmed harnesses find everything fresh and never race each other.
    """
    run_dir = Path(run_dir)
    run_dir.mkdir(parents=True, exist_ok=True)
    log_path = run_dir / 'logs' / 'preflight.log'
    log_path.parent.mkdir(parents=True, exist_ok=True)
    code = (
        "import sys; sys.path.insert(0, sys.argv[1]);"
        "import oracle_harness as o, pin, runner;"
        f"release = pin.target();"
        "o.fixtures(release);"
        "names = runner._preflight_oracle_names(sys.argv[1]);"
        "o.compile_oracle(release, names);"
        "from pathlib import Path;"
        "Path(sys.argv[2]).write_text(str(o.build_probe()), encoding='utf-8');"
        "print('preflight ok', release, len(names), 'oracle classes')"
    )
    with log_path.open('w', encoding='utf-8') as log:
        try:
            done = subprocess.run([sys.executable, '-c', code, str(PARITY_DIR), str((run_dir / 'probe.path').resolve())],
                                  cwd=str(ROOT), env={**os.environ, 'PYTHONHASHSEED': '0'},
                                  stdout=log, stderr=subprocess.STDOUT, timeout=timeout)
        except subprocess.TimeoutExpired:
            return f'timeout after {timeout}s (see {log_path})'
    if done.returncode != 0:
        tail = log_path.read_text(encoding='utf-8', errors='replace')[-1500:]
        return f'preflight failed (exit {done.returncode}): {tail}'
    return 'ok'


# ---------------------------------------------------------------------------
# Report / reproduce / minimize
# ---------------------------------------------------------------------------

def load_run(run_dir):
    run_dir = Path(run_dir)
    plan_path = run_dir / 'plan.json'
    if not plan_path.is_file():
        raise SystemExit(f'no plan.json in {run_dir} (not a runner run dir)')
    plan = json.loads(plan_path.read_text(encoding='utf-8'))
    report_path = run_dir / 'report.json'
    report = json.loads(report_path.read_text(encoding='utf-8')) if report_path.is_file() else None
    return plan, report


def render_report(run_dir):
    """Re-render a finished run from its artifacts. Returns (text, exit_code)."""
    plan, report = load_run(run_dir)
    if report is None:
        lines = [f"run {run_dir}: plan has {len(plan['jobs'])} jobs, no report.json (not executed, or crashed)"]
        for job in plan['jobs']:
            lines.append(f"  ? {job['id']}  ({job['kind']})  reproduce: {job['reproduce']}")
        return '\n'.join(lines), 2
    by_id = {r['id']: r for r in report['jobs']}
    lines = [f"run {run_dir}: seed={report['master_seed']} pin={report['pin']} "
             f"budgets={report['budgets']}  pass={report['summary'].get('pass', 0)} "
             f"fail={report['summary'].get('fail', 0)} error={report['summary'].get('error', 0)} "
             f"timeout={report['summary'].get('timeout', 0)} skipped={report['summary'].get('skipped', 0)}"]
    for warning in report.get('warnings') or []:
        lines.append(f'  warning: {warning}')
    exit_code = 0
    for job in plan['jobs']:
        result = by_id.get(job['id'])
        if result is None:
            lines.append(f"  ? {job['id']}  (no result recorded)")
            exit_code = 1
            continue
        lines.append(f"  {result['status']:<7} {job['id']}  ({result['seconds']}s, exit {result['exit_code']})")
        if result.get('note'):
            lines.append(f"      note: {result['note']}")
        div = result.get('first_divergence')
        if div:
            lines.append(f"      first divergence: {_truncate(div, 500)}")
        if result['status'] != 'pass':
            lines.append(f"      reproduce: {job['reproduce']}")
            exit_code = 1
    return '\n'.join(lines), exit_code


def _retarget(job, new_build_dir):
    """A copy of ``job`` with every path under its old build dir moved to the new one."""
    import copy
    clone = copy.deepcopy(job)
    old = str(Path(job['build_dir']))
    new = str(Path(new_build_dir))
    def swap(value):
        if isinstance(value, str):
            return value.replace(old, new)
        if isinstance(value, list):
            return [swap(v) for v in value]
        if isinstance(value, dict):
            return {k: swap(v) for k, v in value.items()}
        return value
    clone['argv'] = swap(clone['argv'])
    clone['env'] = swap(clone['env'])
    clone['build_dir'] = new
    clone['artifacts'] = swap(clone['artifacts'])
    clone['log'] = str(Path(new).parent.parent / 'logs' / f"{clone['id'].replace('/', '_').replace(':', '_')}.log")
    clone['reproduce'] = shlex.join(clone['argv'])
    return clone


def _run_one(job, run_dir):
    """Run a single (retargeted) job synchronously; return its result dict."""
    plan = {'schema': SCHEMA, 'master_seed': 0, 'pin': True, 'rng_trace': False,
            'budgets': {'cpu': max(1, job['cpu']), 'ram_mib': job['ram_mib'], 'max_parallel': 1},
            'warnings': [], 'jobs': [job]}
    report = run_plan(plan, run_dir)
    return report['jobs'][0]


def _set_flag(argv, flag, value):
    argv = list(argv)
    if flag in argv:
        index = argv.index(flag)
        if index + 1 < len(argv):
            argv[index + 1] = str(value)
            return argv
    argv += [flag, str(value)]
    return argv


def _flag_value(argv, flag):
    if flag in argv:
        index = argv.index(flag)
        if index + 1 < len(argv):
            return argv[index + 1]
    return None


def minimize_job(job, run_dir, *, max_attempts=24, timeout=None):
    """Shrink one failing job; verify each reduction still fails. Returns a record."""
    run_dir = Path(run_dir)
    minimize_dir = run_dir / 'minimize' / job['id'].replace('/', '_').replace(':', '_')
    record = {'id': job['id'], 'kind': job['kind'], 'original': job['reproduce'],
              'meta': job['meta'], 'attempts': [], 'still_fails': False}
    kind = job['kind']
    meta = job['meta'] or {}

    if kind == 'parity' and meta.get('supports_count'):
        original_count = meta.get('count')
        if original_count is None:
            original_count = _flag_value(job['argv'], '--count')
        original_count = int(original_count) if original_count is not None else None
        if not original_count:
            record['note'] = 'no --count recorded; cannot bisect (harness default applies)'
            return record
        seen = {}

        def fails(count):
            if count in seen:
                return seen[count]
            attempt_dir = minimize_dir / f'count-{count}'
            clone = _retarget(job, attempt_dir / 'build')
            clone['argv'] = _set_flag(clone['argv'], '--count', count)
            clone['reproduce'] = shlex.join(clone['argv'])
            if timeout:
                clone['timeout'] = int(timeout)
            result = _run_one(clone, attempt_dir)
            seen[count] = result['status'] != 'pass'
            record['attempts'].append({'count': count, 'status': result['status'], 'exit_code': result['exit_code']})
            if result['status'] != 'pass':
                record['last_failure'] = {'count': count, 'result': result}
            record['last_attempts'] = len(record['attempts'])
            return seen[count]

        minimized, verified, tried = bisect_min_count(fails, original_count, max_attempts=max_attempts)
        record.update({'original_count': original_count, 'minimized_count': minimized,
                       'verified': verified, 'tried_counts': tried})
        record['still_fails'] = bool(seen.get(minimized, False))
        final = _retarget(job, minimize_dir / 'final' / 'build')
        final['argv'] = _set_flag(final['argv'], '--count', minimized)
        final['reproduce'] = shlex.join(final['argv'])
        record['reproduce'] = final['reproduce']
        if record.get('last_failure', {}).get('result', {}).get('first_divergence'):
            record['first_divergence'] = record['last_failure']['result']['first_divergence']
        # Draw-level evidence on the actual mismatch (not just the count):
        # the minimized attempt's traces compared through draw_trace_harness.
        rng = (record.get('last_failure') or {}).get('result', {}).get('rng_first_divergence')
        if rng is not None:
            record['rng_first_divergence'] = rng
        return record

    if kind == 'lockstep':
        result_file = Path(job['build_dir']) / f"{meta.get('scenario', '')}.json"
        divergence_tick = None
        if result_file.is_file():
            data = json.loads(result_file.read_text(encoding='utf-8', errors='replace'))
            divergence_tick = (data.get('divergence') or {}).get('tick')
        original_ticks = meta.get('ticks') or _flag_value(job['argv'], '--ticks')
        if divergence_tick is None:
            record['note'] = 'no divergence tick in the lockstep artifact; nothing to shrink'
            return record
        if divergence_tick == 0:
            record['note'] = 'setup failed before the clock advanced; no ticks to shrink'
            return record
        attempt_dir = minimize_dir / f'ticks-{divergence_tick}'
        clone = _retarget(job, attempt_dir / 'build')
        clone['argv'] = _set_flag(clone['argv'], '--ticks', divergence_tick)
        clone['reproduce'] = shlex.join(clone['argv'])
        if timeout:
            clone['timeout'] = int(timeout)
        result = _run_one(clone, attempt_dir)
        record['attempts'].append({'ticks': int(divergence_tick), 'status': result['status'],
                                   'exit_code': result['exit_code']})
        record['original_ticks'] = int(original_ticks) if original_ticks else None
        record['minimized_ticks'] = int(divergence_tick)
        replay = result.get('first_divergence') or {}
        record['still_fails'] = (result['status'] == 'fail' and
                                 all(replay.get(k) == v for k, v in data['divergence'].items()))
        record['reproduce'] = clone['reproduce']
        if result.get('first_divergence'):
            record['first_divergence'] = result['first_divergence']
        # Minimality evidence: one tick fewer must pass (the original trace
        # already shows ticks < divergence_tick identical; verify cheaply
        # only when the caller allows the extra oracle run).
        return record

    if kind == 'packet':
        attempt_dir = minimize_dir / 'scenario'
        clone = _retarget(job, attempt_dir / 'build')
        if timeout:
            clone['timeout'] = int(timeout)
        result = _run_one(clone, attempt_dir)
        record['attempts'].append({'scenario': meta.get('scenario'), 'status': result['status'],
                                   'exit_code': result['exit_code']})
        record['minimized'] = f"single scenario {meta.get('scenario')}"
        record['still_fails'] = result['status'] != 'pass'
        record['reproduce'] = clone['reproduce']
        if result.get('first_divergence'):
            record['first_divergence'] = result['first_divergence']
        return record

    minimize_arg = meta.get('minimize_arg')
    if minimize_arg:
        original = _flag_value(job['argv'], minimize_arg)
        if original is not None:
            def fails_generic(count):
                attempt_dir = minimize_dir / f'{minimize_arg}-{count}'
                clone = _retarget(job, attempt_dir / 'build')
                clone['argv'] = _set_flag(clone['argv'], minimize_arg, count)
                clone['reproduce'] = shlex.join(clone['argv'])
                result = _run_one(clone, attempt_dir)
                record['attempts'].append({minimize_arg: count, 'status': result['status']})
                return result['status'] != 'pass'
            minimized, verified, tried = bisect_min_count(fails_generic, int(original), max_attempts=max_attempts)
            record.update({'minimized_value': minimized, 'verified': verified, 'tried': tried,
                           'still_fails': verified})
            final = _retarget(job, minimize_dir / 'final' / 'build')
            final['argv'] = _set_flag(final['argv'], minimize_arg, minimized)
            record['reproduce'] = shlex.join(final['argv'])
            return record

    record['note'] = ('no mechanical reduction for this kind; reproduce the recorded command '
                      '(save round trips minimize to rerunning the staged diff)')
    attempt_dir = minimize_dir / 'reproduce'
    clone = _retarget(job, attempt_dir / 'build')
    if timeout:
        clone['timeout'] = int(timeout)
    result = _run_one(clone, attempt_dir)
    record['attempts'].append({'status': result['status'], 'exit_code': result['exit_code']})
    record['still_fails'] = result['status'] != 'pass'
    record['reproduce'] = clone['reproduce']
    return record


def minimize_run(run_dir, *, job_id=None, max_attempts=24, timeout=None):
    """Minimize every failing job (or one named job) in a finished run."""
    run_dir = Path(run_dir)
    plan, report = load_run(run_dir)
    if report is None:
        raise SystemExit(f'{run_dir} has no report.json; run it first')
    by_id = {r['id']: r for r in report['jobs']}
    selected = []
    for job in plan['jobs']:
        result = by_id.get(job['id'])
        if job_id and job['id'] != job_id:
            continue
        if result is None or result['status'] == 'pass':
            continue
        if job['kind'] == 'lockstep' and not result.get('first_divergence'):
            continue
        selected.append((job, result))
    if job_id and not selected:
        raise SystemExit(f'job {job_id} is not a failing job in {run_dir}')
    records = []
    for job, result in selected:
        record = minimize_job(job, run_dir, max_attempts=max_attempts, timeout=timeout)
        record['original_status'] = result['status']
        records.append(record)
    out = {'schema': SCHEMA, 'run_dir': str(run_dir), 'jobs': records}
    target = run_dir / 'minimize' / 'report.json'
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(json.dumps(out, indent=1, ensure_ascii=False), encoding='utf-8')
    return out


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def _csv(text):
    return [part.strip() for part in str(text).split(',') if part.strip()] if text else []


def _load_manifest(path):
    data = json.loads(Path(path).read_text(encoding='utf-8'))
    if isinstance(data, dict):
        return data.get('jobs') or []
    return data


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest='command', required=True)

    p_list = sub.add_parser('list', help='discover the real workflows (spawns no oracle)')
    p_list.add_argument('--kind', action='append', choices=('parity', 'lockstep', 'packet', 'save', 'generic'))
    p_list.add_argument('--json', action='store_true')

    p_run = sub.add_parser('run', help='plan and execute jobs under resource permits')
    p_run.add_argument('jobs', nargs='*', help='job/scenario name fragments to select (same as --only)')
    p_run.add_argument('--kind', action='append', choices=('parity', 'lockstep', 'packet', 'save', 'generic'))
    p_run.add_argument('--only', action='append', help='name fragment (repeatable)')
    p_run.add_argument('--seed', type=int, default=1, help='master seed (default 1)')
    p_run.add_argument('--count', type=int, default=None, help='parity --count override')
    p_run.add_argument('--shards', type=int, default=1, help='split parity --count into N seeded shards')
    p_run.add_argument('--ticks', type=int, default=None, help='lockstep ticks / redstone --ticks override')
    p_run.add_argument('--run-dir', type=Path, default=None)
    p_run.add_argument('--force', action='store_true', help='reuse --run-dir even if plan.json exists')
    p_run.add_argument('--cpu', type=int, default=None, help='CPU permit budget')
    p_run.add_argument('--ram-mib', type=int, default=None, help='RAM permit budget (MiB)')
    p_run.add_argument('--jobs-max', type=int, default=None, help='max parallel processes')
    p_run.add_argument('--timeout', type=int, default=None, help='per-job timeout seconds (overrides kind defaults)')
    p_run.add_argument('--fail-fast', action='store_true', help='cancel pending jobs after the first failure')
    p_run.add_argument('--dry-run', action='store_true', help='write plan.json and stop')
    p_run.add_argument('--no-preflight', action='store_true', help='skip the parity fixture/oracle/probe warmup')
    p_run.add_argument('--no-pin', action='store_true', help='do not pin bot names/seeds (legacy wall-clock names)')
    p_run.add_argument('--rng-trace', action='store_true', help='set PARITY_RNG_TRACE/BEICHEN_RNG_TRACE per job')
    p_run.add_argument('--manifest', type=Path, default=None, help='generic jobs JSON: [{"id","cmd",...}]')
    p_run.add_argument('--parity-arg', action='append', default=[], help='extra arg appended to every parity harness (repeatable)')
    p_run.add_argument('--ours', help='lockstep ours endpoint host:rconPort:pass[@gamePort]')
    p_run.add_argument('--oracle', help='lockstep oracle endpoint or $LOCKSTEP_ORACLE')
    p_run.add_argument('--packet-ours', help='packet ours endpoint host:port:rconPort:pass')
    p_run.add_argument('--packet-oracle', help='packet oracle endpoint host:port:rconPort:pass')
    p_run.add_argument('--packet-scenarios', help='comma list of packet scenarios (default: all discovered)')
    p_run.add_argument('--lockstep-scenarios', help='comma list of lockstep scenarios (default: all)')
    p_run.add_argument('--packet-freeze', action='store_true', help='tick freeze both servers around each packet scenario')
    p_run.add_argument('--save-source', help='save_diff --source world (default run/worlds/oracle-copy)')
    p_run.add_argument('--save-slot', type=int, default=6)
    p_run.add_argument('--save-oracle-port', type=int, default=25580)

    p_report = sub.add_parser('report', help='re-render a finished run')
    p_report.add_argument('run_dir', type=Path)

    p_min = sub.add_parser('minimize', help='shrink failing jobs and verify the reduction still fails')
    p_min.add_argument('run_dir', type=Path)
    p_min.add_argument('--job', help='only this job id')
    p_min.add_argument('--max-attempts', type=int, default=24)
    p_min.add_argument('--timeout', type=int, default=None)

    p_repro = sub.add_parser('reproduce', help='print (or execute) the recorded commands of failing jobs')
    p_repro.add_argument('run_dir', type=Path)
    p_repro.add_argument('--job', help='only this job id')
    p_repro.add_argument('--execute', action='store_true')
    p_repro.add_argument('--all', action='store_true', help='include passing jobs')

    args = parser.parse_args(argv)

    if args.command == 'list':
        kinds = args.kind or ['parity', 'lockstep', 'packet', 'save']
        listing = {}
        if 'parity' in kinds:
            listing['parity'] = [{'name': h['name'], 'supports_seed': h['supports_seed'],
                                  'supports_count': h['supports_count'], 'build_flag': h['build_flag'],
                                  'default_count': h['default_count']} for h in discover_harnesses()]
        if 'lockstep' in kinds:
            listing['lockstep'] = lockstep_scenarios()
        if 'packet' in kinds:
            names, method = packet_scenarios()
            listing['packet'] = names
            listing['packet_discovery'] = method
        if 'save' in kinds:
            listing['save'] = ['roundtrip']
        if args.json:
            print(json.dumps(listing, indent=1))
        else:
            for kind, value in listing.items():
                if isinstance(value, list):
                    print(f'{kind}: {len(value)}')
                    for entry in value:
                        print(f'  {entry}')
                else:
                    print(f'{kind}: {value}')
        return 0

    if args.command == 'run':
        kinds = tuple(args.kind or (['generic'] if args.manifest else ['parity']))
        only = tuple((args.only or []) + list(args.jobs or []))
        run_dir = args.run_dir or (ROOT / 'run' / 'parity-runner' / f'seed-{args.seed}')
        if (run_dir / 'plan.json').is_file() and not args.force and not args.dry_run:
            raise SystemExit(f'{run_dir} already has a plan.json; pass --run-dir elsewhere or --force')
        manifest_jobs = _load_manifest(args.manifest) if args.manifest else []
        if args.manifest and 'generic' not in kinds and not args.kind:
            kinds = kinds + ('generic',)
        plan = build_plan(
            run_dir=run_dir, master_seed=args.seed, kinds=kinds, only=only, count=args.count,
            shards=args.shards, ticks=args.ticks, ours=args.ours, oracle=args.oracle or os.environ.get('LOCKSTEP_ORACLE'),
            packet_ours=args.packet_ours, packet_oracle=args.packet_oracle,
            packet_scenarios_arg=_csv(args.packet_scenarios) or None,
            lockstep_scenarios_arg=_csv(args.lockstep_scenarios) or None,
            save_source=args.save_source, save_slot_base=args.save_slot,
            save_oracle_port=args.save_oracle_port, pin=not args.no_pin,
            packet_freeze=args.packet_freeze, rng_trace=args.rng_trace,
            timeout=args.timeout, parity_args=args.parity_arg, manifest_jobs=manifest_jobs,
            cpu_budget=args.cpu, ram_budget=args.ram_mib, max_parallel=args.jobs_max)
        for warning in plan['warnings']:
            print(f'warning: {warning}', file=sys.stderr)
        if not plan['jobs']:
            raise SystemExit('no jobs matched; use list to check job names and --only filters')
        run_dir.mkdir(parents=True, exist_ok=True)
        (run_dir / 'plan.json').write_text(json.dumps(plan, indent=1, ensure_ascii=False), encoding='utf-8')
        print(f'plan: {len(plan["jobs"])} jobs, budgets {plan["budgets"]}, seed {plan["master_seed"]} -> {run_dir}')
        for job in plan['jobs']:
            print(f'  {job["id"]:<40} cpu={job["cpu"]} ram={job["ram_mib"]}MiB  {job["reproduce"]}')
        if args.dry_run:
            return 0
        preflight_status = 'ok'
        warmed_probe = None
        if any(j['kind'] == 'parity' for j in plan['jobs']) and not args.no_preflight:
            print('preflight: warming fixtures, oracle classes, probe (sequential)...', flush=True)
            preflight_status = run_preflight(run_dir)
            print(f'preflight: {preflight_status[:200]}', flush=True)
            if preflight_status == 'ok':
                warmed_probe = (run_dir / 'probe.path').read_text(encoding='utf-8')
        report = run_plan(plan, run_dir, preflight_status=preflight_status, fail_fast=args.fail_fast,
                          warmed_probe=warmed_probe)
        for result in report['jobs']:
            print(f"{result['status']:<7} {result['id']}  ({result['seconds']}s)")
            if result.get('first_divergence'):
                print(f"      first divergence: {_truncate(result['first_divergence'], 400)}")
        print(f"report: {run_dir / 'report.json'}  pass={report['summary']['pass']} "
              f"fail={report['summary']['fail']} error={report['summary']['error']} "
              f"timeout={report['summary']['timeout']} skipped={report['summary']['skipped']}")
        return 1 if report['summary']['fail'] or report['summary']['error'] or \
            report['summary']['timeout'] or report['summary']['skipped'] else 0

    if args.command == 'report':
        text, code = render_report(args.run_dir)
        print(text)
        return code

    if args.command == 'minimize':
        out = minimize_run(args.run_dir, job_id=args.job, max_attempts=args.max_attempts, timeout=args.timeout)
        for record in out['jobs']:
            verdict = 'still fails' if record['still_fails'] else 'DID NOT REPRODUCE'
            print(f"{record['id']}: {verdict}  reproduce: {record.get('reproduce') or record['original']}")
            if record.get('note'):
                print(f"      note: {record['note']}")
        print(f"minimize report: {args.run_dir / 'minimize' / 'report.json'}")
        return 0 if out['jobs'] and all(r['still_fails'] for r in out['jobs']) else 1

    if args.command == 'reproduce':
        plan, report = load_run(args.run_dir)
        by_id = {r['id']: r for r in (report or {}).get('jobs', [])}
        selected = [j for j in plan['jobs']
                    if (not args.job or j['id'] == args.job)
                    and (args.all or args.job or (by_id.get(j['id'], {}).get('status') not in (None, 'pass')))]
        if not selected:
            print('nothing to reproduce (no failing jobs, or pass --all/--job)')
            return 0
        for job in selected:
            print(job['reproduce'])
        if not args.execute:
            return 0
        failed = 0
        for job in selected:
            clone = _retarget(job, args.run_dir / 'reproduce' / job['id'].replace('/', '_').replace(':', '_') / 'build')
            result = _run_one(clone, args.run_dir / 'reproduce' / job['id'].replace('/', '_').replace(':', '_'))
            print(f"{result['status']:<7} {job['id']}")
            failed += result['status'] != 'pass'
        return 1 if failed else 0

    return 2



if __name__ == '__main__':
    sys.exit(main())
