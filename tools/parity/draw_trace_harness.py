#!/usr/bin/env python3
"""Per-stream RNG draw-trace verification for the parity harnesses.

A draw trace is the opt-in per-draw log both sides write when tracing
is enabled (Rust probe: ``BEICHEN_RNG_TRACE=<file>``; Java oracle:
``PARITY_RNG_TRACE=<file>``; ``*_V1=1`` selects the legacy format).
V2 line (single-token fields), one per public draw::

    draw case=0 tick=12 dim=minecraft:overworld sub=random subj=pos:0,0,0 stream=level idx=3 kind=intb val=4:2 at=src/main.rs:123

``idx`` is monotonic per ``(case, dim, sub, subj, stream)``; ``case N``
marker lines precede each harness case. Legacy v1 lines
(``<kind> <value> <at...>``) still parse: they get ``case`` from the
preceding marker, ``tick=-1``, ``dim/sub/subj=-``, ``stream=legacy``
and their sequential per-stream ``idx``.

Verification is **per stream**: records are grouped by
``(case, dim, sub, subj, stream)``, ordered by ``idx`` inside the
group, and compared on kind/value/tick/idx (``at`` is ignored — Rust
file:line and Java vanilla frames never coincide). The global
interleaving of independent streams is ignored, so reordering
whole streams passes. The first divergence is pinpointed as the
earliest ``(tick, idx, key)`` disagreement.

Usage:
    tools/parity/draw_trace_harness.py <oracle-trace> <probe-trace>
    tools/parity/draw_trace_harness.py --self-test
"""
import sys
from dataclasses import dataclass
from pathlib import Path


def sanitize(value):
    if not value:
        return '-'
    return ''.join('_' if c.isspace() or c in '|=' else c for c in value)


@dataclass
class DrawRecord:
    case: int = -1
    tick: int = -1
    dim: str = '-'
    sub: str = '-'
    subj: str = '-'
    stream: str = 'legacy'
    idx: int = 0
    kind: str = ''
    val: str = ''
    at: str = '-'

    @property
    def key(self):
        return f'{self.case}|{self.dim}|{self.sub}|{self.subj}|{self.stream}'

    def to_line(self):
        return (f'draw case={self.case} tick={self.tick} dim={sanitize(self.dim)} '
                f'sub={sanitize(self.sub)} subj={sanitize(self.subj)} stream={sanitize(self.stream)} '
                f'idx={self.idx} kind={sanitize(self.kind)} val={sanitize(self.val)} at={sanitize(self.at)}')


@dataclass
class Divergence:
    key: str
    idx: int
    tick: int
    reason: str  # value|kind|tick|idx|missing-in-probe|missing-in-oracle|duplicate-idx-oracle|duplicate-idx-probe
    oracle: object = None
    probe: object = None

    def describe(self):
        def side(record):
            return '-' if record is None else f'{record.kind}={record.val}'
        return (f'first divergence: stream={self.key} idx={self.idx} tick={self.tick} '
                f'reason={self.reason} oracle={side(self.oracle)} probe={side(self.probe)}')

    __str__ = describe


def parse_line(line):
    """One v2 or v1 trace line -> DrawRecord, or None for markers/blanks."""
    line = line.strip()
    if not line or line.startswith('case '):
        return None
    if line.startswith('draw '):
        rec = DrawRecord()
        for token in line[5:].split():
            field, sep, value = token.partition('=')
            if not sep:
                continue
            if field == 'case':
                rec.case = int(value) if _is_int(value) else -1
            elif field == 'tick':
                rec.tick = int(value) if _is_int(value) else -1
            elif field == 'idx':
                rec.idx = int(value) if _is_int(value) else 0
            elif field in ('dim', 'sub', 'subj', 'stream', 'kind', 'val', 'at'):
                setattr(rec, field, value)
        return rec if rec.kind else None
    parts = line.split(' ', 2)
    if len(parts) < 2:
        return None
    return DrawRecord(kind=parts[0], val=parts[1],
                      at=(parts[2] if len(parts) > 2 else '-').replace(' ', ','))


def _is_int(text):
    try:
        int(text)
        return True
    except ValueError:
        return False


def parse_lines(text):
    """Whole trace -> records; `case N` markers set v1 records' case."""
    records, case, sequential = [], -1, {}
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith('case '):
            case = int(line[5:]) if _is_int(line[5:].strip()) else -1
            continue
        rec = parse_line(line)
        if rec is None:
            continue
        if not line.startswith('draw '):  # v1: sequential per-stream idx
            rec.case = case
            rec.idx = sequential.get(rec.key, 0)
            sequential[rec.key] = rec.idx + 1
        records.append(rec)
    return records


def _group(records):
    groups = {}
    for record in records:
        groups.setdefault(record.key, []).append(record)
    for group in groups.values():
        group.sort(key=lambda r: r.idx)  # stable: file order breaks idx ties
    return groups


def _duplicate(group):
    for prev, cur in zip(group, group[1:]):
        if prev.idx == cur.idx:
            return cur
    return None


def first_divergence(oracle, probe):
    """First per-stream divergence between two record lists, or None."""
    oracle_groups, probe_groups = _group(oracle), _group(probe)
    candidates = []
    for key in sorted(set(oracle_groups) | set(probe_groups)):
        o_stream = oracle_groups.get(key, [])
        p_stream = probe_groups.get(key, [])
        dup = _duplicate(o_stream)
        if dup is not None:
            candidates.append(Divergence(key, dup.idx, dup.tick, 'duplicate-idx-oracle', dup,
                                         next((r for r in p_stream if r.idx == dup.idx), None)))
            continue
        dup = _duplicate(p_stream)
        if dup is not None:
            candidates.append(Divergence(key, dup.idx, dup.tick, 'duplicate-idx-probe',
                                         next((r for r in o_stream if r.idx == dup.idx), None), dup))
            continue
        for position in range(max(len(o_stream), len(p_stream))):
            a = o_stream[position] if position < len(o_stream) else None
            b = p_stream[position] if position < len(p_stream) else None
            if a is not None and b is not None:
                reason = ('kind' if a.kind != b.kind else
                          'value' if a.val != b.val else
                          'tick' if a.tick != b.tick else
                          'idx' if a.idx != b.idx else None)
                if reason:
                    candidates.append(Divergence(key, min(a.idx, b.idx), min(a.tick, b.tick),
                                                 reason, a, b))
                    break
            elif a is not None:
                candidates.append(Divergence(key, a.idx, a.tick, 'missing-in-probe', a, None))
                break
            elif b is not None:
                candidates.append(Divergence(key, b.idx, b.tick, 'missing-in-oracle', None, b))
                break
    if not candidates:
        return None
    return min(candidates, key=lambda d: (d.tick, d.idx, d.key))


def compare_lines(oracle_text, probe_text):
    """Matched record count, raising AssertionError pinpointing the
    first per-stream divergence."""
    oracle, probe = parse_lines(oracle_text), parse_lines(probe_text)
    divergence = first_divergence(oracle, probe)
    if divergence is not None:
        raise AssertionError(divergence.describe())
    return len(oracle)


def compare_traces(oracle_path, probe_path):
    """`compare_lines` over two trace files."""
    return compare_lines(Path(oracle_path).read_text(encoding='utf-8', errors='replace'),
                         Path(probe_path).read_text(encoding='utf-8', errors='replace'))


def _rec(stream, idx, kind='int', val='0', tick=1, case=0):
    return DrawRecord(case=case, tick=tick, stream=stream, idx=idx, kind=kind, val=val)


def self_test():
    # V2 round-trip + v1 sequential idx/case assignment.
    line = _rec('a', 3, 'intb', '4:2').to_line()
    assert parse_line(line).to_line() == line
    v1 = parse_lines('case 4\nint 10 a.rs:1\nint 20 a.rs:2\ncase 5\nint 40 a.rs:3\n')
    assert [(r.case, r.idx, r.stream) for r in v1] == [(4, 0, 'legacy'), (4, 1, 'legacy'), (5, 0, 'legacy')]
    # Reordered independent streams (whole-stream interleaving differs) pass.
    a = [_rec('a', 0, val='1'), _rec('a', 1, val='2')]
    b = [_rec('b', 0, val='9'), _rec('b', 1, val='8')]
    oracle = '\n'.join(r.to_line() for r in [a[0], b[0], a[1], b[1]])
    probe = '\n'.join(r.to_line() for r in [b[0], b[1], a[0], a[1]])
    assert compare_lines(oracle, probe) == 4
    # Mismatch pinpoints the earliest (tick, idx), not the first key.
    bad_b = _rec('b', 0, val='X', tick=2)
    oracle_b = _rec('b', 0, val='9', tick=2)
    late = _rec('a', 5, val='oracle', tick=9)
    late_bad = _rec('a', 5, val='probe', tick=9)
    divergence = first_divergence([late, oracle_b], [late_bad, bad_b])
    assert divergence is not None and divergence.key == oracle_b.key and divergence.reason == 'value', divergence
    assert divergence.tick == 2 and divergence.idx == 0
    try:
        compare_lines(oracle_b.to_line(), bad_b.to_line())
        raise SystemExit('expected mismatch to raise')
    except AssertionError as error:
        assert 'first divergence' in str(error) and 'stream=' in str(error)
    # Missing and duplicate records are pinpointed.
    divergence = first_divergence(a, a[:1])
    assert divergence.reason == 'missing-in-probe' and divergence.idx == 1 and divergence.probe is None
    divergence = first_divergence(a[:1], [a[0], a[0]])
    assert divergence.reason == 'duplicate-idx-probe' and divergence.idx == 0
    # `at` is ignored (Rust file:line vs Java frames).
    other = _rec('a', 0, val='1')
    other.at = 'different.rs:99'
    assert first_divergence([a[0]], [other]) is None
    print('draw_trace_harness self-test ok')


def main(argv):
    if argv == ['--self-test']:
        self_test()
        return 0
    if len(argv) != 2:
        print(__doc__.splitlines()[-5], file=sys.stderr)
        return 2
    try:
        matched = compare_traces(argv[0], argv[1])
    except AssertionError as error:
        print(str(error), file=sys.stderr)
        return 1
    print(f'draw traces match: {matched} records')
    return 0


if __name__ == '__main__':
    raise SystemExit(main(sys.argv[1:]))
