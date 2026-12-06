"""A sharded harness's share of its cases.

derived from horizon-rust/horizon tools/parity_shard.py at ce5086e, MIT

A harness that declares PARITY_SHARDS = n runs as n entries in tools/parity.py, which sets PARITY_SHARD=i/n for
each. Outside the runner PARITY_SHARD is unset and a harness runs everything.

Differences from Horizon's copy: none in behaviour. Horizon keeps this module out of its shared `lab.py` because
every harness imports that file and a change there reruns them all; our harnesses import `oracle_harness` instead,
so the same rule applies to it.
"""
import os


def shard(items):
    """Every n-th item from the i-th, or all of them outside the runner."""
    spec = os.environ.get("PARITY_SHARD")
    if not spec:
        return items
    index, count = map(int, spec.split("/"))
    return items[index - 1::count]


def label():
    """A directory name for this share ("2-4", or "all"): shards run at once and must not share outputs."""
    return os.environ.get("PARITY_SHARD", "all").replace("/", "-")
