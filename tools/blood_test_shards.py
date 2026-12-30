#!/usr/bin/env python3
"""Plan, execute, and verify memory-bounded Blood source-only test cohorts.

Uses ``blood test --list --json`` to build an authoritative inventory, groups
pure ``*_tests.blood`` files and inline non-``*_tests.blood`` test files into
balanced file-atomic cohorts across deterministic partitions, executes each
cohort in a fresh subprocess (explicit file lists without ``-k`` for pure
``*_tests.blood`` cohorts, ``--exact -k`` for inline-test files, never
``--all-reaching``), and verifies that the exact union of raw execution
receipts equals the inventory with zero refused, missing, duplicate, cached,
skipped, or widened cases.

This tool is pure standard-library Python 3 and defaults to source-only runs
(``--skip-tag vanilla``).
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import resource
import stat
import subprocess
import sys
import tempfile
import time
from typing import Any, Iterable

PROFILE_KEYS = (
    "head",
    "compiler_hash",
    "target",
    "release",
    "guard",
    "sanitizer",
    "requested_engine",
)
ZERO_COUNT_KEYS = ("failed", "skipped", "refused", "omitted", "cached")
EMPTY_LIST_KEYS = ("exclusions", "refusals")
MAX_COHORT_TESTS_LIMIT = 450
MAX_COHORT_FILES_LIMIT = 64
DEFAULT_PARTITIONS = 10
DEFAULT_SERVER_MAX_TESTS = 96
DEFAULT_OTHER_MAX_TESTS = 230
DEFAULT_MAX_FILES = 64
DEFAULT_SELECTOR_MODE = "auto"
SELECTOR_MODES = ("auto", "files", "exact-k")
ARCH_CHOICES = ("linux-x86_64", "linux-arm64")
DEFAULT_SKIP_TAG = "vanilla"
DEFAULT_TIMEOUT_SEC = 1200
STDERR_TAIL_BYTES = 4096

PROXY_PACKAGES = frozenset(
    {"xb_proxy_core", "xb_proxy_addons", "xb_via", "xb_ossl", "xbeichen_proxy"}
)
WORLDGEN_PACKAGES = frozenset(
    {"xb_world_core", "xb_world_sim", "xb_light", "xb_anvil"}
)
SERVER_PACKAGES = frozenset({"xb_server", "xbeichen", "xb_native_host"})

_WORKSPACE_MEMBER_RE = re.compile(r'"([^"]+)"')
_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
_SAFE_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]*$")
_O_NOFOLLOW = getattr(os, "O_NOFOLLOW", 0)


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def _is_int(value: Any) -> bool:
    return type(value) is int


def _is_bool(value: Any) -> bool:
    return type(value) is bool


def _is_str(value: Any) -> bool:
    return type(value) is str


def _is_num(value: Any) -> bool:
    return type(value) in (int, float)


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    obj: dict[str, Any] = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate JSON object key: {key!r}")
        obj[key] = value
    return obj


def load_json_bytes(raw: bytes, label: str = "JSON") -> dict[str, Any]:
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"{label}: invalid UTF-8: {exc}") from exc
    try:
        data = json.loads(text, object_pairs_hook=_reject_duplicate_keys)
    except json.JSONDecodeError as exc:
        raise ValueError(f"{label}: invalid JSON: {exc}") from exc
    require(isinstance(data, dict), f"{label}: top-level value must be an object")
    return data


def _read_regular_file_bytes(path: Path, label: str | None = None) -> bytes:
    tag = str(path) if label is None else label
    st = os.lstat(path)
    require(not stat.S_ISLNK(st.st_mode), f"{tag}: symlink refused")
    require(stat.S_ISREG(st.st_mode), f"{tag}: expected regular file")
    fd = os.open(path, os.O_RDONLY | _O_NOFOLLOW)
    try:
        fst = os.fstat(fd)
        require(stat.S_ISREG(fst.st_mode), f"{tag}: expected regular file")
        chunks: list[bytes] = []
        while True:
            chunk = os.read(fd, 1024 * 1024)
            if not chunk:
                break
            chunks.append(chunk)
        return b"".join(chunks)
    finally:
        os.close(fd)


def load_json_file(path: Path) -> dict[str, Any]:
    return load_json_bytes(_read_regular_file_bytes(path), label=str(path))


def _atomic_write_bytes(path: Path, encoded: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(encoded)
            fh.flush()
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def _atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    encoded = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
    _atomic_write_bytes(path, encoded)


def _is_test_file(rel_path: str) -> bool:
    return rel_path.endswith("_tests.blood")


def validate_rel_blood_path(raw_path: Any, repo_root: Path | None = None) -> str:
    require(_is_str(raw_path) and bool(raw_path), f"invalid test file path: {raw_path!r}")
    require("\x00" not in raw_path and "\\" not in raw_path, f"unsafe test file path: {raw_path!r}")
    require(not raw_path.startswith("-"), f"flag-like test file path refused: {raw_path!r}")
    pure = PurePosixPath(raw_path)
    require(not pure.is_absolute(), f"absolute test file path refused: {raw_path!r}")
    parts = pure.parts
    require(bool(parts) and ".." not in parts and "." not in parts, f"non-canonical test file path: {raw_path!r}")
    norm = pure.as_posix()
    require(norm == raw_path, f"non-normalized test file path: {raw_path!r}")
    require(norm.endswith(".blood"), f"non-.blood test file path: {raw_path!r}")
    if repo_root is not None:
        root_resolved = repo_root.resolve()
        cur = root_resolved
        for part in parts:
            cur = cur / part
            require(not cur.is_symlink(), f"symlink test file path refused: {norm}")
        resolved = cur.resolve()
        try:
            resolved.relative_to(root_resolved)
        except ValueError as exc:
            raise ValueError(f"test file path escapes workspace root: {norm}") from exc
        require(resolved.is_file(), f"test file does not exist: {norm}")
    return norm


def validate_test_name(name: Any) -> str:
    require(_is_str(name) and bool(name), f"empty or non-string test name: {name!r}")
    require("\x00" not in name and "\n" not in name and "\r" not in name, f"unsafe control char in test name: {name!r}")
    require(not name.startswith("-"), f"flag-like test name refused for -k selector: {name!r}")
    return name


def validate_skip_tag(tag: str | None) -> str | None:
    if tag is None or tag == "":
        return None
    require("\x00" not in tag and "\n" not in tag and "\r" not in tag, f"unsafe control char in skip tag: {tag!r}")
    require(not tag.startswith("-"), f"flag-like skip tag refused: {tag!r}")
    return tag


def validate_target_for_arch(arch: str, target: str, *, label: str) -> None:
    require(_is_str(target) and bool(target), f"{label}: missing target triple")
    if arch == "linux-x86_64":
        ok = target.startswith("x86_64-") and "linux" in target
    elif arch == "linux-arm64":
        ok = target.startswith("aarch64-") and "linux" in target
    else:
        raise ValueError(f"{label}: unsupported architecture {arch!r}")
    require(ok, f"{label}: target triple {target!r} does not match expected arch {arch!r}")


def _validate_receipt_envelope(data: dict[str, Any], *, expect_listing: bool, label: str) -> tuple[Any, ...]:
    require(_is_bool(data.get("ok")) and data["ok"] is True, f"{label}: receipt ok is not true")
    require(_is_int(data.get("exit_code")) and data["exit_code"] == 0, f"{label}: non-zero exit_code")
    require(data.get("route") == "query-v2", f"{label}: unexpected route {data.get('route')!r}")
    require(data.get("source") == "Default", f"{label}: non-default source {data.get('source')!r}")
    require(_is_bool(data.get("trace")) and data["trace"] is False, f"{label}: trace receipt refused")
    require(data.get("replay") == "", f"{label}: replay receipt refused")
    require(
        _is_bool(data.get("listing")) and data["listing"] is expect_listing,
        f"{label}: expected listing={expect_listing}, got {data.get('listing')!r}",
    )

    head = data.get("head")
    evaluated = data.get("evaluated")
    compiler_hash = data.get("compiler_hash")
    target = data.get("target")
    require(_is_str(head) and bool(head), f"{label}: missing head revision hash")
    require(_is_str(evaluated) and evaluated == head, f"{label}: head/evaluated mismatch")
    require(_is_str(compiler_hash) and bool(compiler_hash), f"{label}: missing compiler_hash")
    require(_is_str(target) and bool(target), f"{label}: missing target triple")
    require(_is_bool(data.get("release")), f"{label}: release must be boolean")
    require(_is_str(data.get("guard")) and bool(data["guard"]), f"{label}: missing guard mode")
    require(_is_str(data.get("sanitizer")) and bool(data["sanitizer"]), f"{label}: missing sanitizer mode")
    require(_is_str(data.get("requested_engine")) and bool(data["requested_engine"]), f"{label}: missing requested_engine")

    for key in ZERO_COUNT_KEYS:
        val = data.get(key)
        require(_is_int(val) and val == 0, f"{label}: receipt has non-zero {key}={val!r}")
    for key in EMPTY_LIST_KEYS:
        val = data.get(key)
        require(isinstance(val, list) and len(val) == 0, f"{label}: receipt contains non-empty {key}")

    return tuple(data[k] for k in PROFILE_KEYS)


@dataclass(frozen=True)
class InventoryEntry:
    name: str
    test_id: str
    path: str


def parse_inventory_receipt(
    data: dict[str, Any],
    *,
    repo_root: Path | None = None,
    require_workspace: bool = False,
    label: str = "inventory",
) -> tuple[tuple[Any, ...], dict[str, InventoryEntry]]:
    profile = _validate_receipt_envelope(data, expect_listing=True, label=label)
    scope = data.get("scope")
    require(scope in ("Workspace", "Reaching", "Local"), f"{label}: unexpected scope {scope!r}")
    if require_workspace:
        require(scope == "Workspace", f"{label}: expected Workspace scope, got {scope!r}")

    choices = data.get("choices")
    require(isinstance(choices, list) and len(choices) > 0, f"{label}: empty or invalid choices list")
    picked = data.get("picked")
    listed = data.get("listed")
    executed = data.get("executed")
    passed = data.get("passed")
    require(_is_int(picked) and picked == len(choices), f"{label}: picked={picked!r} != len(choices)={len(choices)}")
    require(_is_int(listed) and listed == len(choices), f"{label}: listed={listed!r} != len(choices)={len(choices)}")
    require(_is_int(executed) and executed == 0, f"{label}: listing receipt executed={executed!r} != 0")
    require(_is_int(passed) and passed == 0, f"{label}: listing receipt passed={passed!r} != 0")

    entries: dict[str, InventoryEntry] = {}
    for row in choices:
        require(isinstance(row, dict), f"{label}: choice entry must be an object")
        name = validate_test_name(row.get("name"))
        require(name not in entries, f"{label}: duplicate test in inventory: {name}")
        test_id = row.get("id")
        require(_is_str(test_id) and bool(test_id), f"{label}: missing test id for {name}")
        path = validate_rel_blood_path(row.get("path"), repo_root=repo_root)
        require(_is_bool(row.get("cached")) and row["cached"] is False, f"{label}: cached entry in inventory: {name}")
        require(row.get("refusal") == "", f"{label}: refused entry in inventory: {name}")
        require(_is_int(row.get("depth")) and row["depth"] == 0, f"{label}: unexpected widened depth for {name}: {row.get('depth')!r}")
        require(row.get("reason") == "Direct", f"{label}: unexpected non-Direct reason for {name}: {row.get('reason')!r}")
        entries[name] = InventoryEntry(name=name, test_id=test_id, path=path)
    return profile, entries


def parse_execution_receipt(
    data: dict[str, Any],
    *,
    repo_root: Path | None = None,
    label: str = "receipt",
) -> tuple[tuple[Any, ...], dict[str, InventoryEntry]]:
    profile = _validate_receipt_envelope(data, expect_listing=False, label=label)
    scope = data.get("scope")
    require(scope in ("Workspace", "Reaching", "Local"), f"{label}: unexpected scope {scope!r}")

    choices = data.get("choices")
    require(isinstance(choices, list) and len(choices) > 0, f"{label}: empty or invalid choices list")
    picked = data.get("picked")
    listed = data.get("listed")
    executed = data.get("executed")
    passed = data.get("passed")
    require(_is_int(listed) and listed == 0, f"{label}: execution receipt has listed={listed!r}")
    require(_is_int(picked) and picked == len(choices), f"{label}: picked={picked!r} != len(choices)={len(choices)}")
    require(_is_int(executed) and executed == len(choices), f"{label}: executed={executed!r} != len(choices)={len(choices)}")
    require(_is_int(passed) and passed == len(choices), f"{label}: passed={passed!r} != len(choices)={len(choices)}")

    entries: dict[str, InventoryEntry] = {}
    for row in choices:
        require(isinstance(row, dict), f"{label}: choice entry must be an object")
        name = validate_test_name(row.get("name"))
        require(name not in entries, f"{label}: duplicate test in receipt: {name}")
        test_id = row.get("id")
        require(_is_str(test_id) and bool(test_id), f"{label}: missing test id for {name}")
        path = validate_rel_blood_path(row.get("path"), repo_root=repo_root)
        require(_is_bool(row.get("cached")) and row["cached"] is False, f"{label}: cached test refused: {name}")
        require(row.get("refusal") == "", f"{label}: refused test: {name} ({row.get('refusal')!r})")
        require(_is_int(row.get("depth")) and row["depth"] == 0, f"{label}: widened test depth refused for {name}: {row.get('depth')!r}")
        require(row.get("reason") == "Direct", f"{label}: non-Direct selection refused for {name}: {row.get('reason')!r}")

        cone = row.get("cone")
        engine = row.get("engine")
        cases = row.get("cases")
        require(_is_str(cone) and bool(cone), f"{label}: missing cone hash for {name}")
        require(_is_str(engine) and bool(engine), f"{label}: missing engine for {name}")
        require(_is_int(cases) and cases > 0, f"{label}: invalid cases={cases!r} for {name}")

        obs = row.get("observation")
        require(isinstance(obs, dict), f"{label}: missing observation for {name}")
        require(obs.get("stop") == "Complete", f"{label}: incomplete test stop={obs.get('stop')!r} for {name}")
        require(_is_bool(obs.get("budget_reached")) and obs["budget_reached"] is False, f"{label}: budget reached for {name}")
        require(obs.get("engine") == engine, f"{label}: observation engine mismatch for {name}")
        ran = obs.get("ran")
        require(_is_int(ran) and ran == cases, f"{label}: observation ran={ran!r} != cases={cases!r} for {name}")

        entries[name] = InventoryEntry(name=name, test_id=test_id, path=path)
    return profile, entries


def verify_exact_union(
    expected_profile: tuple[Any, ...],
    expected_entries: dict[str, InventoryEntry],
    receipts: Iterable[tuple[str, dict[str, Any]]],
    *,
    repo_root: Path | None = None,
) -> int:
    remaining = dict(expected_entries)
    receipt_count = 0
    for label, data in receipts:
        receipt_count += 1
        actual_profile, actual_entries = parse_execution_receipt(data, repo_root=repo_root, label=label)
        require(actual_profile == expected_profile, (
            f"{label}: profile mismatch (expected {expected_profile!r}, got {actual_profile!r})"
        ))
        for name, entry in actual_entries.items():
            require(name in remaining, f"{label}: duplicate or unexpected test result: {name}")
            want = remaining[name]
            require(entry.path == want.path, f"{label}: path changed for {name} (expected {want.path}, got {entry.path})")
            require(entry.test_id == want.test_id, f"{label}: id changed for {name} (expected {want.test_id}, got {entry.test_id})")
            del remaining[name]
    require(receipt_count > 0, "no execution receipts provided")
    if remaining:
        sample = ", ".join(sorted(remaining)[:5])
        raise ValueError(f"{len(remaining)} missing test result(s): {sample}")
    return receipt_count


def package_of_path(rel_path: str) -> tuple[str, str]:
    parts = PurePosixPath(rel_path).parts
    require(
        len(parts) >= 3 and parts[0] in ("apps", "pkg", "plugins"),
        f"cannot determine workspace package for {rel_path}",
    )
    return parts[0], parts[1]


def family_of_package(root_dir: str, package: str) -> str:
    if root_dir == "plugins":
        return "plugins"
    if package in PROXY_PACKAGES:
        return "proxy"
    if package.startswith("xb_worldgen") or package in WORLDGEN_PACKAGES:
        return "worldgen"
    if package in SERVER_PACKAGES:
        return "server"
    return "core"


@dataclass(frozen=True)
class CohortSpec:
    cohort_id: str
    family: str
    partition: int
    selector_mode: str
    packages: tuple[str, ...]
    files: tuple[str, ...]
    tests: tuple[str, ...]

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.cohort_id,
            "family": self.family,
            "partition": self.partition,
            "selector_mode": self.selector_mode,
            "packages": list(self.packages),
            "files": list(self.files),
            "tests": list(self.tests),
        }


@dataclass(frozen=True)
class _FileUnit:
    family: str
    package: str
    path: str
    is_test_file: bool
    tests: tuple[str, ...]


def _greedy_contiguous_pack(
    units: list[_FileUnit],
    limit: int,
    max_files: int,
) -> list[list[_FileUnit]]:
    buckets: list[list[_FileUnit]] = []
    cur: list[_FileUnit] = []
    cur_tests = 0
    for unit in units:
        n_tests = len(unit.tests)
        if cur and (cur_tests + n_tests > limit or len(cur) >= max_files):
            buckets.append(cur)
            cur = []
            cur_tests = 0
        cur.append(unit)
        cur_tests += n_tests
    if cur:
        buckets.append(cur)
    return buckets


def _pack_balanced_files(
    units: list[_FileUnit],
    *,
    max_tests: int,
    max_files: int,
) -> list[list[_FileUnit]]:
    if not units:
        return []
    for unit in units:
        require(
            len(unit.tests) <= MAX_COHORT_TESTS_LIMIT,
            f"single file {unit.path} has {len(unit.tests)} tests, exceeding hard limit {MAX_COHORT_TESTS_LIMIT}",
        )

    k = len(_greedy_contiguous_pack(units, max_tests, max_files))
    if k <= 1:
        return [list(units)]

    # Minimize the maximum non-singleton cohort size without exceeding k buckets.
    lo = max((len(u.tests) for u in units if len(u.tests) <= max_tests), default=1)
    hi = max_tests
    while lo < hi:
        mid = (lo + hi) // 2
        if len(_greedy_contiguous_pack(units, mid, max_files)) <= k:
            hi = mid
        else:
            lo = mid + 1

    buckets = _greedy_contiguous_pack(units, lo, max_files)
    # Rebalance adjacent boundaries to eliminate tiny tail cohorts while keeping order and caps.
    # Each move strictly decreases sum(bucket_tests^2), guaranteeing termination.
    changed = True
    while changed:
        changed = False
        for i in range(len(buckets) - 1):
            left, right = buckets[i], buckets[i + 1]
            s_left = sum(len(u.tests) for u in left)
            s_right = sum(len(u.tests) for u in right)
            while len(left) > 1 and len(right) < max_files:
                moved = left[-1]
                m_tests = len(moved.tests)
                if s_right + m_tests <= lo and s_right + m_tests <= max_tests and s_left - s_right > m_tests:
                    left.pop()
                    right.insert(0, moved)
                    s_left -= m_tests
                    s_right += m_tests
                    changed = True
                else:
                    break
            while len(right) > 1 and len(left) < max_files:
                moved = right[0]
                m_tests = len(moved.tests)
                if s_left + m_tests <= lo and s_left + m_tests <= max_tests and s_right - s_left > m_tests:
                    right.pop(0)
                    left.append(moved)
                    s_right -= m_tests
                    s_left += m_tests
                    changed = True
                else:
                    break
    return buckets


def _assign_partitions(cohorts: list[CohortSpec], partitions: int) -> list[CohortSpec]:
    server_test = [c for c in cohorts if c.family == "server"]
    server_inline = [c for c in cohorts if c.family == "server-inline"]
    other = [c for c in cohorts if c.family not in ("server", "server-inline")]

    if server_test:
        if other and partitions >= 4:
            non_server_min = min(3, len(other))
        elif other and partitions >= 2:
            non_server_min = 1
        else:
            non_server_min = 0
        server_partitions = min(len(server_test), max(1, partitions - non_server_min))
    else:
        server_partitions = 0

    assigned: dict[int, list[CohortSpec]] = {p: [] for p in range(1, partitions + 1)}
    loads: dict[int, int] = {p: 0 for p in range(1, partitions + 1)}

    if server_test:
        server_slots = list(range(1, server_partitions + 1))
        for cohort in sorted(server_test, key=lambda c: (-len(c.tests), c.cohort_id)):
            slot = min(server_slots, key=lambda p: (loads[p], p))
            assigned[slot].append(cohort)
            loads[slot] += len(cohort.tests)
        for cohort in sorted(server_inline, key=lambda c: (-len(c.tests), c.cohort_id)):
            slot = min(server_slots, key=lambda p: (loads[p], p))
            assigned[slot].append(cohort)
            loads[slot] += len(cohort.tests)
        other_slots = list(range(server_partitions + 1, partitions + 1)) or server_slots
        other_pool = other
    else:
        other_slots = list(range(1, partitions + 1))
        other_pool = server_inline + other

    for cohort in sorted(other_pool, key=lambda c: (-len(c.tests), c.cohort_id)):
        slot = min(other_slots, key=lambda p: (loads[p], p))
        assigned[slot].append(cohort)
        loads[slot] += len(cohort.tests)

    result: list[CohortSpec] = []
    for p in range(1, partitions + 1):
        ordered = sorted(assigned[p], key=lambda c: (c.family, c.cohort_id))
        for cohort in ordered:
            result.append(
                CohortSpec(
                    cohort_id=cohort.cohort_id,
                    family=cohort.family,
                    partition=p,
                    selector_mode=cohort.selector_mode,
                    packages=cohort.packages,
                    files=cohort.files,
                    tests=cohort.tests,
                )
            )
    return result


def build_plan(
    entries: dict[str, InventoryEntry],
    *,
    partitions: int = DEFAULT_PARTITIONS,
    server_max_tests: int = DEFAULT_SERVER_MAX_TESTS,
    other_max_tests: int = DEFAULT_OTHER_MAX_TESTS,
    max_files: int = DEFAULT_MAX_FILES,
    selector_mode: str = DEFAULT_SELECTOR_MODE,
) -> list[CohortSpec]:
    require(_is_int(partitions) and partitions >= 1, "partitions must be a positive integer")
    require(
        _is_int(server_max_tests) and 1 <= server_max_tests <= MAX_COHORT_TESTS_LIMIT,
        f"server_max_tests must be in 1..{MAX_COHORT_TESTS_LIMIT}",
    )
    require(
        _is_int(other_max_tests) and 1 <= other_max_tests <= MAX_COHORT_TESTS_LIMIT,
        f"other_max_tests must be in 1..{MAX_COHORT_TESTS_LIMIT}",
    )
    require(
        _is_int(max_files) and 1 <= max_files <= MAX_COHORT_FILES_LIMIT,
        f"max_files must be in 1..{MAX_COHORT_FILES_LIMIT}",
    )
    require(selector_mode in SELECTOR_MODES, f"selector_mode must be one of {SELECTOR_MODES}")
    require(bool(entries), "cannot plan cohorts from empty inventory")

    by_file: dict[str, list[str]] = {}
    for entry in entries.values():
        by_file.setdefault(entry.path, []).append(entry.name)

    file_units: list[_FileUnit] = []
    for path in sorted(by_file):
        root_dir, package = package_of_path(path)
        family = family_of_package(root_dir, package)
        file_units.append(
            _FileUnit(
                family=family,
                package=package,
                path=path,
                is_test_file=_is_test_file(path),
                tests=tuple(sorted(by_file[path])),
            )
        )

    inline_units = [u for u in file_units if not u.is_test_file]
    if selector_mode == "files" and inline_units:
        sample = ", ".join(u.path for u in inline_units[:5])
        raise ValueError(
            f"--selector-mode=files refuses {len(inline_units)} non-*_tests.blood inline test file(s): {sample}"
        )

    groups: dict[str, list[_FileUnit]] = {}
    for unit in file_units:
        if unit.is_test_file:
            groups.setdefault(unit.family, []).append(unit)
        elif unit.family == "server":
            groups.setdefault("server-inline", []).append(unit)
        else:
            groups.setdefault("other-inline", []).append(unit)

    unassigned: list[CohortSpec] = []
    for group_name in sorted(groups):
        is_inline = group_name.endswith("-inline")
        if group_name == "other-inline":
            ordered_units = sorted(groups[group_name], key=lambda u: (u.family, u.package, u.path))
        else:
            ordered_units = sorted(groups[group_name], key=lambda u: (u.package, u.path))

        cap = server_max_tests if group_name in ("server", "server-inline") else other_max_tests
        if selector_mode == "auto":
            cohort_mode = "exact-k" if is_inline else "files"
        else:
            cohort_mode = selector_mode

        buckets = _pack_balanced_files(ordered_units, max_tests=cap, max_files=max_files)
        for idx, bucket in enumerate(buckets, 1):
            pkgs = tuple(sorted({u.package for u in bucket}))
            files = tuple(sorted(u.path for u in bucket))
            tests = tuple(sorted(name for u in bucket for name in u.tests))
            unassigned.append(
                CohortSpec(
                    cohort_id=f"{group_name}-{idx:02d}",
                    family=group_name,
                    partition=0,
                    selector_mode=cohort_mode,
                    packages=pkgs,
                    files=files,
                    tests=tests,
                )
            )

    cohorts = _assign_partitions(unassigned, partitions)
    _validate_plan_partition(
        entries,
        cohorts,
        partitions=partitions,
        server_max_tests=server_max_tests,
        other_max_tests=other_max_tests,
        max_files=max_files,
        selector_mode=selector_mode,
    )
    return cohorts


def _validate_plan_partition(
    entries: dict[str, InventoryEntry],
    cohorts: list[CohortSpec],
    *,
    partitions: int,
    server_max_tests: int,
    other_max_tests: int,
    max_files: int,
    selector_mode: str,
) -> None:
    seen_ids: set[str] = set()
    seen_files: set[str] = set()
    seen_tests: set[str] = set()
    for cohort in cohorts:
        require(
            _SAFE_ID_RE.fullmatch(cohort.cohort_id) is not None,
            f"unsafe cohort id: {cohort.cohort_id!r}",
        )
        require(cohort.cohort_id not in seen_ids, f"duplicate cohort id: {cohort.cohort_id}")
        seen_ids.add(cohort.cohort_id)
        require(1 <= cohort.partition <= partitions, f"cohort {cohort.cohort_id} has invalid partition {cohort.partition}")
        require(1 <= len(cohort.files) <= max_files, f"cohort {cohort.cohort_id} exceeds max_files={max_files}")

        cap = server_max_tests if cohort.family in ("server", "server-inline") else other_max_tests
        if len(cohort.files) == 1:
            require(
                1 <= len(cohort.tests) <= MAX_COHORT_TESTS_LIMIT,
                f"singleton cohort {cohort.cohort_id} exceeds hard limit {MAX_COHORT_TESTS_LIMIT}",
            )
        else:
            require(
                1 <= len(cohort.tests) <= cap,
                f"cohort {cohort.cohort_id} has {len(cohort.tests)} tests, exceeding cap={cap}",
            )

        is_inline = cohort.family.endswith("-inline")
        want_mode = ("exact-k" if is_inline else "files") if selector_mode == "auto" else selector_mode
        require(
            cohort.selector_mode == want_mode,
            f"cohort {cohort.cohort_id} has selector_mode={cohort.selector_mode!r}, expected {want_mode!r}",
        )
        if cohort.selector_mode == "files":
            require(
                all(_is_test_file(rel) for rel in cohort.files),
                f"cohort {cohort.cohort_id} mixes non-*_tests.blood file into files mode",
            )

        for rel in cohort.files:
            require(rel not in seen_files, f"file split across cohorts: {rel}")
            seen_files.add(rel)

        for name in cohort.tests:
            require(name in entries, f"plan references unknown test: {name}")
            require(name not in seen_tests, f"plan assigns test more than once: {name}")
            seen_tests.add(name)

        expected_files = tuple(sorted({entries[name].path for name in cohort.tests}))
        require(cohort.files == expected_files, f"cohort {cohort.cohort_id} file selector mismatch")
        expected_pkgs = tuple(sorted({package_of_path(rel)[1] for rel in cohort.files}))
        require(cohort.packages == expected_pkgs, f"cohort {cohort.cohort_id} package list mismatch")

        argv = build_cohort_argv(cohort, blood_bin="blood", skip_tag=DEFAULT_SKIP_TAG, offline=False)
        require("--all-reaching" not in argv, f"cohort {cohort.cohort_id} argv contains forbidden --all-reaching")

    missing = set(entries) - seen_tests
    require(not missing, f"plan omitted {len(missing)} test(s): {', '.join(sorted(missing)[:5])}")


def _skip_inline_ws(text: str, pos: int) -> int:
    n = len(text)
    while pos < n and text[pos] in " \t":
        pos += 1
    return pos


def scan_blood_test_decls(text: str) -> list[tuple[int, str, tuple[str, ...]]]:
    """Scan top-level Blood ``test "..." {`` and ``test "..." (...) {`` declarations.

    Respects line comments (``//``), triple-quoted strings (``\"\"\"``), raw strings
    (``r"..."`` / ``r#"..."#``), double-quoted strings, char literals (including
    ``'"'``), and preceding ``@tag("...")`` attributes.
    """
    n = len(text)
    i = 0
    line = 1
    brace_depth = 0
    at_line_start = True
    pending_tags: list[str] = []
    decls: list[tuple[int, str, tuple[str, ...]]] = []

    while i < n:
        ch = text[i]
        if ch == "\n":
            line += 1
            at_line_start = True
            i += 1
            continue
        if at_line_start and ch in " \t\r":
            i += 1
            continue
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
            continue

        if at_line_start and brace_depth == 0:
            at_line_start = False
            if text.startswith("@tag", i) and (i + 4 >= n or not (text[i + 4].isalnum() or text[i + 4] == "_")):
                j = _skip_inline_ws(text, i + 4)
                if j < n and text[j] == "(":
                    j = _skip_inline_ws(text, j + 1)
                    if j < n and text[j] == '"':
                        k = j + 1
                        while k < n and text[k] not in '"\n':
                            k += 1
                        if k < n and text[k] == '"':
                            tag = text[j + 1 : k]
                            k = _skip_inline_ws(text, k + 1)
                            if k < n and text[k] == ")":
                                pending_tags.append(tag)
                                i = k + 1
                                continue
            if text.startswith("test", i) and i + 4 < n and text[i + 4] in " \t":
                j = _skip_inline_ws(text, i + 4)
                if j < n and text[j] == '"':
                    k = j + 1
                    buf: list[str] = []
                    while k < n and text[k] != "\n":
                        if text[k] == "\\" and k + 1 < n:
                            buf.append(text[k : k + 2])
                            k += 2
                            continue
                        if text[k] == '"':
                            break
                        buf.append(text[k])
                        k += 1
                    if k < n and text[k] == '"':
                        m = _skip_inline_ws(text, k + 1)
                        if m < n and text[m] in "{(":
                            decls.append((line, "".join(buf), tuple(pending_tags)))
                            pending_tags = []
                            if text[m] == "{":
                                brace_depth += 1
                            i = m + 1
                            continue
            if ch != "@":
                pending_tags = []
        else:
            at_line_start = False

        if text.startswith('"""', i):
            i += 3
            while i < n and not text.startswith('"""', i):
                if text[i] == "\n":
                    line += 1
                i += 1
            if i < n:
                i += 3
            continue
        if ch == "r" and i + 1 < n and text[i + 1] in '"#':
            hashes = 0
            j = i + 1
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                end_tok = '"' + ("#" * hashes)
                i = j + 1
                while i < n and not text.startswith(end_tok, i):
                    if text[i] == "\n":
                        line += 1
                    i += 1
                if i < n:
                    i += len(end_tok)
                continue
        if ch == '"':
            i += 1
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    if text[i + 1] == "\n":
                        line += 1
                    i += 2
                    continue
                if text[i] == '"':
                    i += 1
                    break
                if text[i] == "\n":
                    line += 1
                i += 1
            continue
        if ch == "'":
            j = i + 1
            if j < n and text[j] == "\\":
                j += 2
                if j < n and text[j] == "{":
                    while j < n and text[j] not in "}\n":
                        j += 1
                    if j < n and text[j] == "}":
                        j += 1
                if j < n and text[j] == "'":
                    i = j + 1
                    continue
            elif j + 1 < n and text[j] != "\n" and text[j + 1] == "'":
                i = j + 2
                continue
            i += 1
            continue
        if ch == "{":
            brace_depth += 1
        elif ch == "}":
            brace_depth = max(0, brace_depth - 1)
        i += 1
    return decls


def discover_workspace_blood_files(repo_root: Path) -> list[str]:
    ws_file = repo_root / "workspace.blood"
    require(ws_file.is_file(), f"missing workspace manifest: {ws_file}")
    text = ws_file.read_text(encoding="utf-8")
    uncommented = "\n".join(line.split("//", 1)[0] for line in text.splitlines())
    match = re.search(r"\bmembers\s*:\s*\[([^\]]*)\]", uncommented, re.S)
    require(match is not None, "workspace.blood missing members list")
    patterns = _WORKSPACE_MEMBER_RE.findall(match.group(1))
    require(bool(patterns), "workspace.blood members list is empty")

    pkg_dirs: set[Path] = set()
    root_resolved = repo_root.resolve()
    for pat in patterns:
        require(".." not in PurePosixPath(pat).parts and not pat.startswith("/"), f"unsafe workspace member pattern: {pat}")
        for cand in sorted(root_resolved.glob(pat)):
            if cand.is_dir() and not cand.is_symlink() and (cand / "package.blood").is_file():
                resolved = cand.resolve()
                resolved.relative_to(root_resolved)
                pkg_dirs.add(resolved)

    files: list[str] = []
    for pkg_dir in sorted(pkg_dirs):
        for dirpath, dirnames, filenames in os.walk(pkg_dir):
            dirnames.sort()
            for fn in sorted(filenames):
                if not fn.endswith(".blood"):
                    continue
                full = Path(dirpath) / fn
                if full.is_symlink():
                    continue
                files.append(full.resolve().relative_to(root_resolved).as_posix())
    return sorted(files)


def verify_source_coverage(
    repo_root: Path,
    entries: dict[str, InventoryEntry],
    *,
    skip_tag: str | None = DEFAULT_SKIP_TAG,
    source_files: Iterable[str] | None = None,
) -> tuple[int, list[str]]:
    if source_files is None:
        rel_files = discover_workspace_blood_files(repo_root)
    else:
        rel_files = [validate_rel_blood_path(p, repo_root=repo_root) for p in source_files]

    inv_counts: dict[str, int] = {}
    for entry in entries.values():
        inv_counts[entry.path] = inv_counts.get(entry.path, 0) + 1

    expected_counts: dict[str, int] = {}
    skip_only_files: list[str] = []
    for rel in sorted(set(rel_files)):
        text = (repo_root / rel).read_text(encoding="utf-8")
        decls = scan_blood_test_decls(text)
        if not decls:
            continue
        active = 0
        skipped = 0
        for _, _, tags in decls:
            if skip_tag and skip_tag in tags:
                skipped += 1
            else:
                active += 1
        if active > 0:
            expected_counts[rel] = active
        elif skipped > 0:
            skip_only_files.append(rel)

    mismatches: list[str] = []
    all_paths = sorted(set(expected_counts) | set(inv_counts))
    for rel in all_paths:
        want = expected_counts.get(rel, 0)
        got = inv_counts.get(rel, 0)
        if want != got:
            mismatches.append(f"{rel}: source={want} inventory={got}")
    if mismatches:
        sample = "; ".join(mismatches[:10])
        raise ValueError(f"source coverage mismatch in {len(mismatches)} file(s): {sample}")
    return sum(expected_counts.values()), skip_only_files


def build_inventory_argv(
    *,
    blood_bin: str,
    skip_tag: str | None,
    offline: bool,
    workspace: bool,
    files: list[str],
) -> list[str]:
    clean_tag = validate_skip_tag(skip_tag)
    argv = [blood_bin, "test", "--list"]
    if offline:
        argv.append("--offline")
    if workspace:
        require(not files, "--workspace cannot be combined with explicit --files")
        argv.append("--all-reaching")
    else:
        require(bool(files), "pass --workspace or at least one --files path")
    if clean_tag:
        argv.extend(["--skip-tag", clean_tag])
    argv.append("--json")
    if files:
        argv.extend(files)
    return argv


def build_cohort_argv(
    cohort: CohortSpec,
    *,
    blood_bin: str,
    skip_tag: str | None,
    offline: bool,
) -> list[str]:
    clean_tag = validate_skip_tag(skip_tag)
    for rel in cohort.files:
        validate_rel_blood_path(rel)

    if cohort.selector_mode == "files":
        non_test = [rel for rel in cohort.files if not _is_test_file(rel)]
        require(
            not non_test,
            f"cohort {cohort.cohort_id}: files mode refuses non-*_tests.blood file(s): {', '.join(non_test[:5])}",
        )
        argv = [blood_bin, "test"]
        if offline:
            argv.append("--offline")
        if clean_tag:
            argv.extend(["--skip-tag", clean_tag])
        argv.append("--json")
        argv.extend(cohort.files)
        require("-k" not in argv, "internal error: -k is forbidden in files mode")
    elif cohort.selector_mode == "exact-k":
        argv = [blood_bin, "test", "--exact"]
        if offline:
            argv.append("--offline")
        if clean_tag:
            argv.extend(["--skip-tag", clean_tag])
        for name in cohort.tests:
            validate_test_name(name)
            argv.extend(["-k", name])
        argv.append("--json")
        argv.extend(cohort.files)
    else:
        raise ValueError(f"cohort {cohort.cohort_id}: unknown selector_mode {cohort.selector_mode!r}")

    require("--all-reaching" not in argv, "internal error: --all-reaching is forbidden in cohort execution")
    return argv


def _child_env(*, no_obj_cache: bool, timeout_ms: int | None) -> dict[str, str]:
    env = dict(os.environ)
    env.pop("BLOOD_TEST_ALL_REACHING", None)
    env["BLOOD_NO_VERDICT_CACHE"] = "1"
    if no_obj_cache:
        env["BLOOD_OBJ_CACHE"] = "0"
    if timeout_ms is not None:
        require(timeout_ms > 0, "--timeout-ms must be positive")
        env["BLOOD_TEST_TIMEOUT_MS"] = str(timeout_ms)
    return env


def _tail_text(raw: bytes, limit: int = STDERR_TAIL_BYTES) -> str:
    if not raw:
        return ""
    return raw[-limit:].decode("utf-8", errors="replace").strip()


def _max_child_rss_mib() -> float | None:
    try:
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    except OSError:
        return None
    if sys.platform == "darwin":
        return rss / (1024.0 * 1024.0)
    return rss / 1024.0


def _format_failure_stdout(raw: bytes, *, max_items: int = 10) -> str:
    try:
        data = json.loads(raw.decode("utf-8")) if raw else None
    except (UnicodeDecodeError, ValueError):
        return ""
    if not isinstance(data, dict):
        return ""

    def clip(value: Any, limit: int = 120) -> str:
        if not isinstance(value, str):
            return ""
        text = " ".join(value[: limit * 2].split())
        return text if len(text) <= limit else text[:limit - 3] + "..."

    lines: list[str] = []
    total = 0

    def report(kind: str, row: dict, detail: str) -> None:
        nonlocal total
        total += 1
        if total > max_items:
            return
        name = clip(row.get("name")) or "<unnamed>"
        path = clip(row.get("path"))
        where = f" ({path})" if path else ""
        lines.append(f"{kind}: {name}{where}: {detail}")

    choices = data.get("choices")
    has_refusals = False
    for row in choices if isinstance(choices, list) else ():
        if not isinstance(row, dict):
            continue
        obs = row.get("observation")
        if isinstance(obs, dict) and obs.get("stop") == "Failed":
            report("failed", row, clip(obs.get("detail"), 240) or clip(obs.get("stderr"), 240))
        if reason := clip(row.get("refusal")):
            has_refusals = True
            report("refused", row, reason)

    refusals = data.get("refusals")
    if not has_refusals and isinstance(refusals, list):
        for item in refusals:
            if isinstance(item, dict):
                reason = item.get("reason") or item.get("detail") or item.get("refusal")
                report("refused", item, clip(reason, 240))
            elif reason := clip(item, 240):
                report("refused", {}, reason)

    if total > len(lines):
        lines.append(f"... (+{total - len(lines)} more)")
    return "\n".join(lines)


def run_blood_command(
    argv: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    timeout_sec: int,
    label: str,
) -> tuple[bytes, dict[str, Any], float]:
    require(_is_int(timeout_sec) and timeout_sec > 0, "--timeout-sec must be positive")
    start = time.monotonic()
    try:
        proc = subprocess.run(
            argv,
            cwd=str(cwd),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout_sec,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        elapsed = time.monotonic() - start
        err_tail = _tail_text(exc.stderr if isinstance(exc.stderr, bytes) else b"")
        msg = f"{label}: timed out after {elapsed:.1f}s (limit={timeout_sec}s)"
        if err_tail:
            msg += f"\nstderr tail:\n{err_tail}"
        raise ValueError(msg) from exc
    elapsed = time.monotonic() - start
    if proc.returncode != 0:
        err_tail = _tail_text(proc.stderr)
        parts = [f"{label}: blood exited with code {proc.returncode} after {elapsed:.1f}s"]
        if err_tail:
            parts.append(f"stderr tail:\n{err_tail}")
        if diag := _format_failure_stdout(proc.stdout):
            parts.append(diag)
        elif out_tail := _tail_text(proc.stdout):
            parts.append(f"stdout tail:\n{out_tail}")
        raise ValueError("\n".join(parts))
    return proc.stdout, load_json_bytes(proc.stdout, label=label), elapsed


def _load_inventory_raw_and_parsed(
    inv_path: Path,
    *,
    repo_root: Path,
    require_workspace: bool = False,
) -> tuple[bytes, str, tuple[Any, ...], dict[str, InventoryEntry], dict[str, Any]]:
    raw = _read_regular_file_bytes(inv_path, label=str(inv_path))
    sha = hashlib.sha256(raw).hexdigest()
    data = load_json_bytes(raw, label=str(inv_path))
    profile, entries = parse_inventory_receipt(
        data,
        repo_root=repo_root,
        require_workspace=require_workspace,
        label=str(inv_path),
    )
    return raw, sha, profile, entries, data


def _run_one_cohort(
    cohort: CohortSpec,
    *,
    expected_profile: tuple[Any, ...],
    entries: dict[str, InventoryEntry],
    repo_root: Path,
    blood_bin: str,
    skip_tag: str | None,
    offline: bool,
    no_obj_cache: bool,
    timeout_ms: int | None,
    timeout_sec: int,
    out_path: Path,
) -> tuple[dict[str, Any], float]:
    argv = build_cohort_argv(cohort, blood_bin=blood_bin, skip_tag=skip_tag, offline=offline)
    env = _child_env(no_obj_cache=no_obj_cache, timeout_ms=timeout_ms)
    raw_stdout, data, elapsed = run_blood_command(
        argv,
        cwd=repo_root,
        env=env,
        timeout_sec=timeout_sec,
        label=cohort.cohort_id,
    )
    subset = {name: entries[name] for name in cohort.tests}
    verify_exact_union(expected_profile, subset, [(cohort.cohort_id, data)], repo_root=repo_root)
    _atomic_write_bytes(out_path, raw_stdout)
    return data, elapsed


def _ensure_empty_or_new_dir(out_dir: Path, label: str) -> None:
    if out_dir.is_symlink():
        raise ValueError(f"{label}: symlink directory refused: {out_dir}")
    if out_dir.exists():
        require(out_dir.is_dir(), f"{label}: path exists and is not a directory: {out_dir}")
        existing = sorted(p.name for p in out_dir.iterdir())
        require(not existing, f"{label}: output directory is not empty ({', '.join(existing[:5])})")
    else:
        out_dir.mkdir(parents=True, exist_ok=True)


def _cmd_inventory(args: argparse.Namespace) -> int:
    repo_root = args.repo.resolve()
    skip_tag = validate_skip_tag(args.skip_tag)
    files = [validate_rel_blood_path(p, repo_root=repo_root) for p in args.files]
    argv = build_inventory_argv(
        blood_bin=args.blood_bin,
        skip_tag=skip_tag,
        offline=args.offline,
        workspace=args.workspace,
        files=files,
    )
    env = _child_env(no_obj_cache=False, timeout_ms=args.timeout_ms)
    raw_stdout, data, elapsed = run_blood_command(
        argv,
        cwd=repo_root,
        env=env,
        timeout_sec=args.timeout_sec,
        label="inventory",
    )
    _, entries = parse_inventory_receipt(
        data,
        repo_root=repo_root,
        require_workspace=args.workspace,
        label="inventory",
    )
    skip_only_files: list[str] = []
    if args.verify_source_coverage:
        source_files = None if args.workspace else files
        _, skip_only_files = verify_source_coverage(
            repo_root, entries, skip_tag=skip_tag, source_files=source_files
        )
    _atomic_write_bytes(args.out, raw_stdout)
    rss = _max_child_rss_mib()
    rss_note = f" hiwater_rss_mib={rss:.1f}" if rss is not None else ""
    skip_note = f" skip_tag_only_files={len(skip_only_files)}"
    if skip_only_files:
        skip_note += f" ({','.join(skip_only_files)})"
    print(
        f"ok: inventory scope={data['scope']} tests={len(entries)} "
        f"files={len({e.path for e in entries.values()})} elapsed={elapsed:.1f}s{rss_note}{skip_note}"
    )
    return 0


def _partition_summary(cohorts: list[CohortSpec], partitions: int) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for p in range(1, partitions + 1):
        group = [c for c in cohorts if c.partition == p]
        rows.append(
            {
                "partition": p,
                "cohorts": len(group),
                "tests": sum(len(c.tests) for c in group),
                "files": sum(len(c.files) for c in group),
                "cohort_ids": [c.cohort_id for c in group],
            }
        )
    return rows


def _cmd_plan(args: argparse.Namespace) -> int:
    repo_root = args.repo.resolve()
    _, inv_sha, profile, entries, inv_data = _load_inventory_raw_and_parsed(
        args.inventory, repo_root=repo_root, require_workspace=args.workspace
    )
    cohorts = build_plan(
        entries,
        partitions=args.partitions,
        server_max_tests=args.server_max_tests,
        other_max_tests=args.other_max_tests,
        max_files=args.max_files,
        selector_mode=args.selector_mode,
    )
    summary = _partition_summary(cohorts, args.partitions)
    if args.out is not None:
        payload = {
            "inventory_sha256": inv_sha,
            "scope": inv_data["scope"],
            "profile": dict(zip(PROFILE_KEYS, profile)),
            "partitions": args.partitions,
            "server_max_tests": args.server_max_tests,
            "other_max_tests": args.other_max_tests,
            "max_files": args.max_files,
            "selector_mode": args.selector_mode,
            "total_tests": len(entries),
            "total_files": len({e.path for e in entries.values()}),
            "partition_summary": summary,
            "cohorts": [cohort.to_dict() for cohort in cohorts],
        }
        _atomic_write_json(args.out, payload)

    for row in summary:
        joined = ",".join(row["cohort_ids"]) if row["cohort_ids"] else "(empty)"
        print(
            f"partition-{row['partition']:02d} cohorts={row['cohorts']} "
            f"tests={row['tests']} files={row['files']} [{joined}]"
        )
    for cohort in cohorts:
        print(
            f"  {cohort.cohort_id} p={cohort.partition} mode={cohort.selector_mode} "
            f"tests={len(cohort.tests)} files={len(cohort.files)}"
        )
    print(
        f"ok: planned {len(cohorts)} cohort(s) across {args.partitions} partition(s) "
        f"covering {len(entries)} unique test(s) and {len({e.path for e in entries.values()})} file(s)"
    )
    return 0


def _execute_cohorts(
    cohorts: list[CohortSpec],
    *,
    expected_profile: tuple[Any, ...],
    entries: dict[str, InventoryEntry],
    repo_root: Path,
    receipts_dir: Path,
    blood_bin: str,
    skip_tag: str | None,
    offline: bool,
    no_obj_cache: bool,
    timeout_ms: int | None,
    timeout_sec: int,
    keep_going: bool = False,
    include_partition: bool = False,
) -> tuple[list[tuple[str, dict[str, Any]]], list[dict[str, Any]], float]:
    gha = os.environ.get("GITHUB_ACTIONS") == "true"
    receipt_pairs: list[tuple[str, dict[str, Any]]] = []
    cohort_runs: list[dict[str, Any]] = []
    failures: list[str] = []
    total_start = time.monotonic()

    for cohort in cohorts:
        receipt_path = receipts_dir / f"{cohort.cohort_id}.json"
        if gha:
            print(
                f"::group::cohort {cohort.cohort_id} "
                f"(mode={cohort.selector_mode}, {len(cohort.tests)} tests, {len(cohort.files)} files)"
            )
        try:
            data, elapsed = _run_one_cohort(
                cohort,
                expected_profile=expected_profile,
                entries=entries,
                repo_root=repo_root,
                blood_bin=blood_bin,
                skip_tag=skip_tag,
                offline=offline,
                no_obj_cache=no_obj_cache,
                timeout_ms=timeout_ms,
                timeout_sec=timeout_sec,
                out_path=receipt_path,
            )
        except ValueError as exc:
            print(f"FAIL: {exc}", file=sys.stderr)
            if gha:
                print("::endgroup::")
            failures.append(cohort.cohort_id)
            if not keep_going:
                raise
            continue
        rss = _max_child_rss_mib()
        rss_note = f" hiwater_rss_mib={rss:.1f}" if rss is not None else ""
        print(
            f"ok: {cohort.cohort_id} mode={cohort.selector_mode} "
            f"passed={len(cohort.tests)}/{len(cohort.tests)} files={len(cohort.files)} "
            f"elapsed={elapsed:.1f}s{rss_note}"
        )
        if gha:
            print("::endgroup::")
        receipt_pairs.append((cohort.cohort_id, data))
        run_row: dict[str, Any] = {
            "id": cohort.cohort_id,
            "family": cohort.family,
            "selector_mode": cohort.selector_mode,
            "tests": len(cohort.tests),
            "files": len(cohort.files),
            "elapsed_sec": round(elapsed, 3),
            "hiwater_rss_mib": round(rss, 1) if rss is not None else None,
        }
        if include_partition:
            run_row["partition"] = cohort.partition
        cohort_runs.append(run_row)

    if failures:
        raise ValueError(f"{len(failures)} cohort(s) failed: {', '.join(failures)}")
    return receipt_pairs, cohort_runs, time.monotonic() - total_start


def _cmd_run_partition(args: argparse.Namespace) -> int:
    repo_root = args.repo.resolve()
    skip_tag = validate_skip_tag(args.skip_tag)
    require(_is_int(args.partitions) and args.partitions >= 1, "--partitions must be positive")
    require(
        _is_int(args.partition) and 1 <= args.partition <= args.partitions,
        f"--partition must be in 1..{args.partitions}",
    )
    arch = "" if args.arch is None else args.arch
    if args.arch is not None:
        require(bool(args.arch), "--arch must not be empty")
    git_sha = "" if args.git_sha is None else args.git_sha
    if args.git_sha is not None:
        require(bool(args.git_sha), "--git-sha must not be empty")

    raw_inv, inv_sha, profile, entries, inv_data = _load_inventory_raw_and_parsed(
        args.inventory, repo_root=repo_root, require_workspace=args.workspace
    )
    if arch in ARCH_CHOICES:
        target = profile[PROFILE_KEYS.index("target")]
        validate_target_for_arch(arch, target, label="run-partition")

    if args.verify_source_coverage:
        source_files = None if args.workspace else sorted({e.path for e in entries.values()})
        verify_source_coverage(repo_root, entries, skip_tag=skip_tag, source_files=source_files)

    cohorts = build_plan(
        entries,
        partitions=args.partitions,
        server_max_tests=args.server_max_tests,
        other_max_tests=args.other_max_tests,
        max_files=args.max_files,
        selector_mode=args.selector_mode,
    )
    part_cohorts = [c for c in cohorts if c.partition == args.partition]
    out_dir: Path = args.out_dir
    _ensure_empty_or_new_dir(out_dir, "run-partition")
    receipts_dir = out_dir / "receipts"
    receipts_dir.mkdir(parents=True, exist_ok=True)
    _atomic_write_bytes(out_dir / "inventory.json", raw_inv)

    part_tests = sum(len(c.tests) for c in part_cohorts)
    print(
        f"partition {args.partition}/{args.partitions}: scope={inv_data['scope']} "
        f"cohorts={len(part_cohorts)} tests={part_tests} selector_mode={args.selector_mode}"
    )

    receipt_pairs, cohort_runs, total_elapsed = _execute_cohorts(
        part_cohorts,
        expected_profile=profile,
        entries=entries,
        repo_root=repo_root,
        receipts_dir=receipts_dir,
        blood_bin=args.blood_bin,
        skip_tag=skip_tag,
        offline=args.offline,
        no_obj_cache=args.no_obj_cache,
        timeout_ms=args.timeout_ms,
        timeout_sec=args.timeout_sec,
    )

    if part_cohorts:
        part_subset = {name: entries[name] for c in part_cohorts for name in c.tests}
        verify_exact_union(profile, part_subset, receipt_pairs, repo_root=repo_root)

    meta = {
        "partition": args.partition,
        "partitions": args.partitions,
        "arch": arch,
        "git_sha": git_sha,
        "inventory_sha256": inv_sha,
        "server_max_tests": args.server_max_tests,
        "other_max_tests": args.other_max_tests,
        "max_files": args.max_files,
        "selector_mode": args.selector_mode,
        "expected_cohorts": [c.cohort_id for c in part_cohorts],
        "receipt_files": [f"{c.cohort_id}.json" for c in part_cohorts],
        "tests_passed": part_tests,
        "elapsed_sec": round(total_elapsed, 3),
        "cohort_runs": cohort_runs,
    }
    _atomic_write_json(out_dir / "partition.json", meta)
    print(
        f"ok: partition {args.partition}/{args.partitions} verified {part_tests} unique fresh pass(es) "
        f"across {len(part_cohorts)} cohort(s) in {total_elapsed:.1f}s"
    )
    return 0


def _validate_partition_meta(
    meta: dict[str, Any],
    *,
    partitions: int,
    server_max_tests: int,
    other_max_tests: int,
    max_files: int,
    selector_mode: str,
    expected_arch: str | None,
    expected_git_sha: str | None,
    label: str,
) -> int:
    part_num = meta.get("partition")
    require(_is_int(part_num) and 1 <= part_num <= partitions, f"{label}: invalid partition={part_num!r}")
    require(
        _is_int(meta.get("partitions")) and meta["partitions"] == partitions,
        f"{label}: partitions mismatch (expected {partitions}, got {meta.get('partitions')!r})",
    )
    require(
        _is_int(meta.get("server_max_tests")) and meta["server_max_tests"] == server_max_tests,
        f"{label}: server_max_tests mismatch",
    )
    require(
        _is_int(meta.get("other_max_tests")) and meta["other_max_tests"] == other_max_tests,
        f"{label}: other_max_tests mismatch",
    )
    require(
        _is_int(meta.get("max_files")) and meta["max_files"] == max_files,
        f"{label}: max_files mismatch",
    )
    require(
        _is_str(meta.get("selector_mode")) and meta["selector_mode"] == selector_mode,
        f"{label}: selector_mode mismatch",
    )

    arch = meta.get("arch")
    require(_is_str(arch), f"{label}: arch must be a string")
    if expected_arch is not None:
        require(arch == expected_arch, f"{label}: arch mismatch (expected {expected_arch!r}, got {arch!r})")

    git_sha = meta.get("git_sha")
    require(_is_str(git_sha), f"{label}: git_sha must be a string")
    if expected_git_sha is not None:
        require(
            git_sha == expected_git_sha,
            f"{label}: git_sha mismatch (expected {expected_git_sha!r}, got {git_sha!r})",
        )

    inv_sha = meta.get("inventory_sha256")
    require(
        _is_str(inv_sha) and _SHA256_RE.fullmatch(inv_sha) is not None,
        f"{label}: invalid inventory_sha256",
    )

    expected_cohorts = meta.get("expected_cohorts")
    require(
        isinstance(expected_cohorts, list)
        and all(_is_str(c) and _SAFE_ID_RE.fullmatch(c) is not None for c in expected_cohorts)
        and len(set(expected_cohorts)) == len(expected_cohorts),
        f"{label}: invalid expected_cohorts",
    )

    receipt_files = meta.get("receipt_files")
    require(
        isinstance(receipt_files, list)
        and all(_is_str(f) and f.endswith(".json") and "/" not in f and "\\" not in f for f in receipt_files)
        and len(set(receipt_files)) == len(receipt_files),
        f"{label}: invalid receipt_files",
    )
    want_receipt_files = sorted(f"{cid}.json" for cid in expected_cohorts)
    require(sorted(receipt_files) == want_receipt_files, f"{label}: receipt_files do not match expected_cohorts")

    tests_passed = meta.get("tests_passed")
    require(_is_int(tests_passed) and tests_passed >= 0, f"{label}: invalid tests_passed={tests_passed!r}")
    elapsed_sec = meta.get("elapsed_sec")
    require(_is_num(elapsed_sec) and elapsed_sec >= 0, f"{label}: invalid elapsed_sec={elapsed_sec!r}")
    cohort_runs = meta.get("cohort_runs")
    require(
        isinstance(cohort_runs, list) and all(isinstance(r, dict) for r in cohort_runs),
        f"{label}: invalid cohort_runs",
    )
    return part_num


def _cmd_verify_partitions(args: argparse.Namespace) -> int:
    repo_root = args.repo.resolve()
    skip_tag = validate_skip_tag(args.skip_tag)
    require(_is_int(args.partitions) and args.partitions >= 1, "--partitions must be positive")
    if args.expected_git_sha is not None:
        require(bool(args.expected_git_sha), "--expected-git-sha must not be empty")

    receipts_root: Path = args.receipts_root
    root_st = os.lstat(receipts_root)
    require(not stat.S_ISLNK(root_st.st_mode), f"receipts root symlink refused: {receipts_root}")
    require(stat.S_ISDIR(root_st.st_mode), f"receipts root is not a directory: {receipts_root}")

    root_entries = sorted(receipts_root.iterdir(), key=lambda p: p.name)
    require(bool(root_entries), f"receipts root is empty: {receipts_root}")
    for entry in root_entries:
        st = os.lstat(entry)
        require(not stat.S_ISLNK(st.st_mode), f"symlink refused in receipts root: {entry.name}")
        require(stat.S_ISDIR(st.st_mode), f"unexpected non-directory entry in receipts root: {entry.name}")

    ref_profile: tuple[Any, ...] | None = None
    ref_entries: dict[str, InventoryEntry] | None = None
    ref_name_to_path: dict[str, str] | None = None
    ref_arch: str | None = None
    ref_git_sha: str | None = None
    part_meta: dict[int, dict[str, Any]] = {}
    entries_by_part: dict[int, dict[str, InventoryEntry]] = {}
    receipt_paths_by_part: dict[int, dict[str, Path]] = {}

    expected_dir_contents = {"inventory.json", "partition.json", "receipts"}
    for pdir in root_entries:
        children = sorted(pdir.iterdir(), key=lambda p: p.name)
        child_names = {c.name for c in children}
        require(
            child_names == expected_dir_contents,
            f"{pdir.name}: unexpected directory layout {sorted(child_names)} (expected {sorted(expected_dir_contents)})",
        )
        for child in children:
            cst = os.lstat(child)
            require(not stat.S_ISLNK(cst.st_mode), f"{pdir.name}/{child.name}: symlink refused")
            if child.name == "receipts":
                require(stat.S_ISDIR(cst.st_mode), f"{pdir.name}/receipts must be a directory")
            else:
                require(stat.S_ISREG(cst.st_mode), f"{pdir.name}/{child.name} must be a regular file")

        meta_path = pdir / "partition.json"
        meta = load_json_file(meta_path)
        part_num = _validate_partition_meta(
            meta,
            partitions=args.partitions,
            server_max_tests=args.server_max_tests,
            other_max_tests=args.other_max_tests,
            max_files=args.max_files,
            selector_mode=args.selector_mode,
            expected_arch=args.expected_arch,
            expected_git_sha=args.expected_git_sha,
            label=f"{pdir.name}/partition.json",
        )
        require(part_num not in part_meta, f"duplicate partition {part_num} (also in {pdir.name})")

        inv_path = pdir / "inventory.json"
        _, inv_sha, profile, entries, _ = _load_inventory_raw_and_parsed(
            inv_path, repo_root=repo_root, require_workspace=args.workspace
        )
        require(
            inv_sha == meta["inventory_sha256"],
            f"{pdir.name}/inventory.json: sha256 mismatch vs partition.json",
        )
        if args.expected_arch is not None:
            target = profile[PROFILE_KEYS.index("target")]
            validate_target_for_arch(args.expected_arch, target, label=f"{pdir.name}/inventory.json")

        # Compare profile, (name, path), arch, and git_sha across partitions;
        # inventory_sha256 and store-local test IDs are bound strictly per partition
        # so warm and cold BLOOD_DB caches across runners do not false-fail.
        name_to_path = {name: entry.path for name, entry in entries.items()}
        if ref_profile is None:
            ref_profile = profile
            ref_entries = entries
            ref_name_to_path = name_to_path
            ref_arch = meta["arch"]
            ref_git_sha = meta["git_sha"]
        else:
            require(profile == ref_profile, f"{pdir.name}: inventory profile differs across partitions")
            require(name_to_path == ref_name_to_path, f"{pdir.name}: inventory (name, path) map differs across partitions")
            require(meta["arch"] == ref_arch, f"{pdir.name}: arch differs across partitions")
            require(meta["git_sha"] == ref_git_sha, f"{pdir.name}: git_sha differs across partitions")

        rdir = pdir / "receipts"
        rpaths: dict[str, Path] = {}
        for rchild in sorted(rdir.iterdir(), key=lambda p: p.name):
            rst = os.lstat(rchild)
            require(not stat.S_ISLNK(rst.st_mode), f"{pdir.name}/receipts/{rchild.name}: symlink refused")
            require(stat.S_ISREG(rst.st_mode), f"{pdir.name}/receipts/{rchild.name}: expected regular file")
            require(rchild.name.endswith(".json"), f"{pdir.name}/receipts/{rchild.name}: unexpected non-JSON file")
            rpaths[rchild.name] = rchild
        require(
            sorted(rpaths) == sorted(meta["receipt_files"]),
            f"{pdir.name}/receipts: files {sorted(rpaths)} do not match metadata {sorted(meta['receipt_files'])}",
        )
        part_meta[part_num] = meta
        entries_by_part[part_num] = entries
        receipt_paths_by_part[part_num] = rpaths

    expected_parts = set(range(1, args.partitions + 1))
    seen_parts = set(part_meta)
    missing_parts = sorted(expected_parts - seen_parts)
    extra_parts = sorted(seen_parts - expected_parts)
    require(
        not missing_parts and not extra_parts,
        f"partition set mismatch: missing={missing_parts} extra={extra_parts}",
    )

    assert ref_profile is not None and ref_entries is not None and ref_name_to_path is not None
    if args.verify_source_coverage:
        source_files = None if args.workspace else sorted(set(ref_name_to_path.values()))
        verify_source_coverage(repo_root, ref_entries, skip_tag=skip_tag, source_files=source_files)

    cohorts = build_plan(
        ref_entries,
        partitions=args.partitions,
        server_max_tests=args.server_max_tests,
        other_max_tests=args.other_max_tests,
        max_files=args.max_files,
        selector_mode=args.selector_mode,
    )

    # Parse every raw execution receipt once, verify per-partition store-local IDs
    # and profile, then verify global (name, path) exact union and cohort subsets.
    parsed_receipts: list[tuple[CohortSpec, str, dict[str, InventoryEntry]]] = []
    remaining_union = dict(ref_name_to_path)
    for part_num in range(1, args.partitions + 1):
        want_cohorts = [c for c in cohorts if c.partition == part_num]
        want_ids = sorted(c.cohort_id for c in want_cohorts)
        meta = part_meta[part_num]
        require(
            sorted(meta["expected_cohorts"]) == want_ids,
            f"partition {part_num}: expected_cohorts {sorted(meta['expected_cohorts'])} != plan {want_ids}",
        )
        want_tests = sum(len(c.tests) for c in want_cohorts)
        require(
            meta["tests_passed"] == want_tests,
            f"partition {part_num}: tests_passed={meta['tests_passed']} != plan {want_tests}",
        )
        part_entries = entries_by_part[part_num]
        rpaths = receipt_paths_by_part[part_num]
        for cohort in want_cohorts:
            fname = f"{cohort.cohort_id}.json"
            require(fname in rpaths, f"partition {part_num}: missing receipt {fname}")
            label = f"p{part_num}/{fname}"
            data = load_json_file(rpaths[fname])
            actual_profile, actual_entries = parse_execution_receipt(data, repo_root=repo_root, label=label)
            require(
                actual_profile == ref_profile,
                f"{label}: profile mismatch (expected {ref_profile!r}, got {actual_profile!r})",
            )
            for name, entry in actual_entries.items():
                require(name in part_entries, f"{label}: duplicate or unexpected test result: {name}")
                want_part = part_entries[name]
                require(
                    entry.path == want_part.path,
                    f"{label}: path changed for {name} (expected {want_part.path}, got {entry.path})",
                )
                require(
                    entry.test_id == want_part.test_id,
                    f"{label}: id changed for {name} (expected {want_part.test_id}, got {entry.test_id})",
                )
                require(name in remaining_union, f"{label}: duplicate or unexpected test result: {name}")
                del remaining_union[name]
            parsed_receipts.append((cohort, label, actual_entries))

    require(bool(parsed_receipts), "no execution receipts provided")
    if remaining_union:
        sample = ", ".join(sorted(remaining_union)[:5])
        raise ValueError(f"{len(remaining_union)} missing test result(s): {sample}")

    for cohort, label, actual_entries in parsed_receipts:
        want_names = set(cohort.tests)
        got_names = set(actual_entries)
        extra = sorted(got_names - want_names)
        missing = sorted(want_names - got_names)
        require(
            not extra and not missing,
            f"{label}: receipt does not match cohort {cohort.cohort_id} (extra={extra[:5]}, missing={missing[:5]})",
        )

    verified_count = len(parsed_receipts)
    arch_note = f" arch={args.expected_arch}" if args.expected_arch else ""
    print(
        f"ok: verified exact union of {len(ref_name_to_path)} unique fresh pass(es) across "
        f"{verified_count} cohort receipt(s) and {args.partitions} partition(s){arch_note}"
    )
    return 0


def _cmd_run_all(args: argparse.Namespace) -> int:
    repo_root = args.repo.resolve()
    skip_tag = validate_skip_tag(args.skip_tag)
    _, inv_sha, profile, entries, inv_data = _load_inventory_raw_and_parsed(
        args.inventory, repo_root=repo_root, require_workspace=args.workspace
    )
    skip_only_files: list[str] = []
    if args.verify_source_coverage:
        source_files = None if args.workspace else sorted({e.path for e in entries.values()})
        _, skip_only_files = verify_source_coverage(
            repo_root, entries, skip_tag=skip_tag, source_files=source_files
        )
    cohorts = build_plan(
        entries,
        partitions=args.partitions,
        server_max_tests=args.server_max_tests,
        other_max_tests=args.other_max_tests,
        max_files=args.max_files,
        selector_mode=args.selector_mode,
    )
    out_dir: Path = args.out_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    print(
        f"plan: scope={inv_data['scope']} cohorts={len(cohorts)} partitions={args.partitions} "
        f"tests={len(entries)} files={len({e.path for e in entries.values()})} "
        f"selector_mode={args.selector_mode}"
    )

    receipt_pairs, cohort_runs, total_elapsed = _execute_cohorts(
        cohorts,
        expected_profile=profile,
        entries=entries,
        repo_root=repo_root,
        receipts_dir=out_dir,
        blood_bin=args.blood_bin,
        skip_tag=skip_tag,
        offline=args.offline,
        no_obj_cache=args.no_obj_cache,
        timeout_ms=args.timeout_ms,
        timeout_sec=args.timeout_sec,
        keep_going=args.keep_going,
        include_partition=True,
    )

    verified_receipts = verify_exact_union(profile, entries, receipt_pairs, repo_root=repo_root)
    rss = _max_child_rss_mib()
    summary = {
        "inventory_sha256": inv_sha,
        "scope": inv_data["scope"],
        "cohorts": verified_receipts,
        "tests_passed": len(entries),
        "files_covered": len({e.path for e in entries.values()}),
        "skip_tag": skip_tag,
        "skip_tag_only_files": skip_only_files,
        "total_elapsed_sec": round(total_elapsed, 3),
        "hiwater_rss_mib": round(rss, 1) if rss is not None else None,
        "cohort_runs": cohort_runs,
    }
    _atomic_write_json(out_dir / "summary.json", summary)
    rss_note = f" hiwater_rss_mib={rss:.1f}" if rss is not None else ""
    print(
        f"ok: {inv_data['scope']} exact union verified: {len(entries)} unique fresh passes "
        f"across {verified_receipts} cohort(s) in {total_elapsed:.1f}s{rss_note}"
    )
    return 0


def _cmd_check(args: argparse.Namespace) -> int:
    repo_root = args.repo.resolve()
    skip_tag = validate_skip_tag(args.skip_tag)
    _, _, profile, entries, inv_data = _load_inventory_raw_and_parsed(
        args.inventory, repo_root=repo_root, require_workspace=args.workspace
    )
    if args.verify_source_coverage:
        source_files = None if args.workspace else sorted({e.path for e in entries.values()})
        verify_source_coverage(repo_root, entries, skip_tag=skip_tag, source_files=source_files)
    receipts = [(str(p), load_json_file(p)) for p in args.results]
    count = verify_exact_union(profile, entries, receipts, repo_root=repo_root)
    print(f"ok: {inv_data['scope']} exact union verified: {len(entries)} unique fresh passes, {count} receipt(s)")
    return 0


def _add_common_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--repo", type=Path, default=Path.cwd(), help="Workspace root directory")
    parser.add_argument("--skip-tag", default=DEFAULT_SKIP_TAG, help="Tag excluded from source-only runs")


def _add_cohort_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--server-max-tests",
        type=int,
        default=DEFAULT_SERVER_MAX_TESTS,
        help="Target max tests per server cohort (hard cap 450)",
    )
    parser.add_argument(
        "--other-max-tests",
        type=int,
        default=DEFAULT_OTHER_MAX_TESTS,
        help="Target max tests per non-server cohort (hard cap 450)",
    )
    parser.add_argument(
        "--max-files",
        type=int,
        default=DEFAULT_MAX_FILES,
        help="Maximum .blood files per cohort",
    )
    parser.add_argument(
        "--selector-mode",
        choices=SELECTOR_MODES,
        default=DEFAULT_SELECTOR_MODE,
        help="auto: files for *_tests.blood and exact-k for inline; files: refuse inline; exact-k: force --exact -k",
    )


def _add_exec_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--blood-bin", default="blood", help="Blood CLI executable")
    parser.add_argument("--offline", action="store_true", help="Pass --offline to blood test")
    parser.add_argument("--no-obj-cache", action="store_true", help="Set BLOOD_OBJ_CACHE=0 for cohort runs")
    parser.add_argument("--timeout-ms", type=int, default=None, help="Override BLOOD_TEST_TIMEOUT_MS")
    parser.add_argument(
        "--timeout-sec",
        type=int,
        default=DEFAULT_TIMEOUT_SEC,
        help="Per-command wall-clock timeout in seconds",
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Plan, run, and verify memory-bounded Blood source-only test cohorts."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    inv = sub.add_parser("inventory", help="Query authoritative Blood test inventory via --list --json")
    _add_common_args(inv)
    inv.add_argument("--out", type=Path, required=True, help="Output inventory JSON path")
    inv.add_argument("--workspace", action="store_true", help="List entire workspace via --list --all-reaching")
    inv.add_argument("--files", nargs="*", default=[], help="Explicit .blood files for focused listing")
    inv.add_argument("--verify-source-coverage", action="store_true", help="Cross-check inventory vs source decls")
    inv.add_argument("--blood-bin", default="blood", help="Blood CLI executable")
    inv.add_argument("--offline", action="store_true", help="Pass --offline to blood test")
    inv.add_argument("--timeout-ms", type=int, default=None, help="Override BLOOD_TEST_TIMEOUT_MS")
    inv.add_argument("--timeout-sec", type=int, default=DEFAULT_TIMEOUT_SEC, help="Command timeout in seconds")

    plan = sub.add_parser("plan", help="Pack an inventory into balanced file-atomic cohorts and partitions")
    _add_common_args(plan)
    _add_cohort_args(plan)
    plan.add_argument("--partitions", type=int, default=DEFAULT_PARTITIONS, help="Number of deterministic partitions")
    plan.add_argument("--workspace", action="store_true")
    plan.add_argument("--out", type=Path, default=None, help="Optional plan JSON output path")
    plan.add_argument("inventory", type=Path)

    run_part = sub.add_parser("run-partition", help="Run one deterministic partition and write raw receipts")
    _add_common_args(run_part)
    _add_cohort_args(run_part)
    _add_exec_args(run_part)
    run_part.add_argument("--workspace", action="store_true")
    run_part.add_argument("--verify-source-coverage", action="store_true")
    run_part.add_argument("--partitions", type=int, default=DEFAULT_PARTITIONS, help="Total partition count")
    run_part.add_argument("--partition", type=int, required=True, help="1-indexed partition to execute")
    run_part.add_argument("--arch", default=None, help="Architecture label recorded in partition.json")
    run_part.add_argument("--git-sha", default=None, help="Source revision SHA recorded in partition.json")
    run_part.add_argument("--out-dir", type=Path, required=True, help="Directory for inventory.json, partition.json, receipts/")
    run_part.add_argument("inventory", type=Path)

    ver_part = sub.add_parser("verify-partitions", help="Verify exact union across all N partition artifact directories")
    _add_common_args(ver_part)
    _add_cohort_args(ver_part)
    ver_part.add_argument("--workspace", action="store_true")
    ver_part.add_argument("--verify-source-coverage", action="store_true")
    ver_part.add_argument("--partitions", type=int, required=True, help="Expected total partition count")
    ver_part.add_argument("--expected-arch", choices=ARCH_CHOICES, default=None, help="Required arch and target triple")
    ver_part.add_argument("--expected-git-sha", default=None, help="Required git_sha in every partition.json")
    ver_part.add_argument("--receipts-root", type=Path, required=True, help="Root containing partition artifact directories")

    run_all = sub.add_parser("run-all", help="Run every cohort sequentially and verify exact union")
    _add_common_args(run_all)
    _add_cohort_args(run_all)
    _add_exec_args(run_all)
    run_all.add_argument("--partitions", type=int, default=DEFAULT_PARTITIONS, help="Partition count for ordering")
    run_all.add_argument("--workspace", action="store_true")
    run_all.add_argument("--verify-source-coverage", action="store_true")
    run_all.add_argument("--keep-going", action="store_true", help="Continue remaining cohorts after failure")
    run_all.add_argument("--out-dir", type=Path, required=True, help="Directory for cohort receipts and summary.json")
    run_all.add_argument("inventory", type=Path)

    chk = sub.add_parser("check", help="Verify exact union of execution receipts against inventory")
    _add_common_args(chk)
    chk.add_argument("--workspace", action="store_true")
    chk.add_argument("--verify-source-coverage", action="store_true")
    chk.add_argument("inventory", type=Path)
    chk.add_argument("results", nargs="+", type=Path)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    dispatch = {
        "inventory": _cmd_inventory,
        "plan": _cmd_plan,
        "run-partition": _cmd_run_partition,
        "verify-partitions": _cmd_verify_partitions,
        "run-all": _cmd_run_all,
        "check": _cmd_check,
    }
    return dispatch[args.command](args)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, TypeError, KeyError) as exc:
        sys.exit(f"blood_test_shards: {exc}")
