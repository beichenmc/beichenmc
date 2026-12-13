"""A sharded harness's share of its cases.

derived from horizon-rust/horizon tools/parity_shard.py at ce5086e, MIT

A harness that declares ``PARITY_SHARDS = n`` (module-level int) runs as n
entries under the unified runner (``tools/parity/runner.py``, which sets
``PARITY_SHARD=i/n`` for each and emits exactly n jobs). Outside the runner
PARITY_SHARD is unset and a harness runs everything. A malformed or
out-of-range spec — including an empty one — is an error, never a silent
full run: a shard that quietly ran everything would double-count cases in
the aggregate report.

Sharding is exactly-once by construction: ``items[index-1::count]`` over
the shards partitions any list (named cases included) with disjoint,
covering slices. The runner never combines this with its own ``--count``
slicing: ``--count`` harnesses are partitioned by seeded count slices and
receive no ``PARITY_SHARD`` at all, so a harness must apply at most one of
the two mechanisms to its case list.

Differences from Horizon's copy: malformed/out-of-range specs raise instead of slicing. Horizon keeps this module out of its shared `lab.py` because
every harness imports that file and a change there reruns them all; our harnesses import `oracle_harness` instead,
so the same rule applies to it.
"""
import os


def parse(spec):
    """``(index, count)`` for a ``PARITY_SHARD`` spec, validated (1-based index)."""
    try:
        index_text, count_text = spec.split("/")
        index, count = int(index_text), int(count_text)
    except (ValueError, AttributeError) as exc:
        raise ValueError(f'PARITY_SHARD={spec!r}: want "<index>/<count>" of integers') from exc
    if count < 1 or not 1 <= index <= count:
        raise ValueError(f'PARITY_SHARD={spec!r}: index must be within 1..count')
    return index, count


def shard(items):
    """Every n-th item from the i-th, or all of them outside the runner."""
    spec = os.environ.get("PARITY_SHARD")
    if spec is None:
        return list(items)
    index, count = parse(spec)
    return list(items)[index - 1::count]


def label():
    """A directory name for this share ("2-4", or "all"): shards run at once and must not share outputs."""
    spec = os.environ.get("PARITY_SHARD")
    if spec is None:
        return "all"
    parse(spec)
    return spec.replace("/", "-")
