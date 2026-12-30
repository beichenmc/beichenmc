#!/usr/bin/env python3
"""Offline unit and behavioral CLI tests for tools/blood_test_shards.py."""

from __future__ import annotations

import copy
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import blood_test_shards as shards  # noqa: E402

REPO_ROOT = TOOLS_DIR.parent
SCRIPT_PATH = TOOLS_DIR / "blood_test_shards.py"


def make_choice(
    name: str,
    test_id: str,
    path: str,
    *,
    listing: bool = False,
    cases: int = 1,
    engine: str = "native",
    depth: int = 0,
    reason: str = "Direct",
    cached: bool = False,
    refusal: str = "",
    stop: str = "Complete",
    budget_reached: bool = False,
    obs_engine: str | None = None,
    ran: int | None = None,
) -> dict:
    if listing:
        return {
            "name": name,
            "id": test_id,
            "path": path,
            "depth": depth,
            "reason": reason,
            "cone": "",
            "tier": "",
            "process": False,
            "engine": "",
            "limit_ms": 0,
            "first": 0,
            "cases": 0,
            "widths": [],
            "tape": False,
            "fibers": False,
            "refusal": refusal,
            "observation": None,
            "cached": cached,
            "replay_passed": False,
        }
    return {
        "name": name,
        "id": test_id,
        "path": path,
        "depth": depth,
        "reason": reason,
        "cone": "a" * 64,
        "tier": "Pure",
        "process": False,
        "engine": engine,
        "limit_ms": 90000,
        "first": 0,
        "cases": cases,
        "widths": [],
        "tape": False,
        "fibers": False,
        "refusal": refusal,
        "observation": {
            "engine": engine if obs_engine is None else obs_engine,
            "stop": stop,
            "ran": cases if ran is None else ran,
            "budget_reached": budget_reached,
            "detail": "",
            "seed": None,
            "stdout": "",
            "stderr": "",
            "rerun": "",
            "original": "",
            "reduced": "",
            "confirmations": 0,
            "probes": 0,
            "probe_limit": 0,
            "steps": 0,
            "edges": 0,
            "milestones": 0,
            "corpus": 0,
            "events": 0,
            "history": [],
            "frames": [],
            "cutover": "",
        },
        "cached": cached,
        "replay_passed": False,
    }


def make_receipt(
    choices: list[dict],
    *,
    listing: bool = False,
    scope: str = "Workspace",
    head: str = "1" * 64,
    evaluated: str | None = None,
    target: str = "x86_64-unknown-linux-gnu",
    compiler_hash: str = "c" * 64,
    release: bool = False,
    guard: str = "off",
    sanitizer: str = "none",
    requested_engine: str = "auto",
    ok: bool = True,
    exit_code: int = 0,
    failed: int = 0,
    skipped: int = 0,
    refused: int = 0,
    omitted: int = 0,
    cached: int = 0,
    exclusions: list | None = None,
    refusals: list | None = None,
) -> dict:
    n = len(choices)
    return {
        "route": "query-v2",
        "scope": scope,
        "head": head,
        "generation": 1,
        "evaluated": head if evaluated is None else evaluated,
        "target": target,
        "compiler_hash": compiler_hash,
        "source": "Default",
        "search_seconds": 0,
        "replay": "",
        "requested_engine": requested_engine,
        "release": release,
        "guard": guard,
        "sanitizer": sanitizer,
        "trace": False,
        "listing": listing,
        "choices": choices,
        "exclusions": [] if exclusions is None else exclusions,
        "refusals": [] if refusals is None else refusals,
        "listed": n if listing else 0,
        "picked": n,
        "executed": 0 if listing else n,
        "cached": cached,
        "passed": 0 if listing else n,
        "failed": failed,
        "skipped": skipped,
        "refused": refused,
        "omitted": omitted,
        "ok": ok,
        "exit_code": exit_code,
    }


def _recompute_sha_in_meta(part_dir: Path) -> None:
    inv_sha = hashlib.sha256((part_dir / "inventory.json").read_bytes()).hexdigest()
    meta_path = part_dir / "partition.json"
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    meta["inventory_sha256"] = inv_sha
    meta_path.write_text(json.dumps(meta, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def _update_receipt(receipt_path: Path, mutate) -> None:
    data = json.loads(receipt_path.read_text(encoding="utf-8"))
    mutate(data)
    receipt_path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


class BloodTestShardsTest(unittest.TestCase):
    def _create_fixture_repo(self, root: Path) -> list[tuple[str, str, str]]:
        (root / "workspace.blood").write_text(
            'Workspace {\n    members: [\n        "apps/*",\n        "pkg/*",\n        "plugins/*",\n    ]\n}\n',
            encoding="utf-8",
        )
        files = {
            "apps/app_a/package.blood": 'Package { name: "app_a" }\n',
            "apps/app_a/alpha_tests.blood": (
                'namespace app_a\n'
                'test "alpha one" {\n    assert true\n}\n'
                'test "alpha\'s two" {\n    assert true\n}\n'
                '@tag("vanilla")\n'
                'test "alpha vanilla" {\n    assert true\n}\n'
            ),
            "apps/app_a/main.blood": (
                'namespace app_a\n'
                'pub fn helper() -> bool {\n'
                '    let q = \'"\'\n'
                '    let raw = r#"test "not a test" {"#\n'
                '    let triple = """\n'
                'test "also not a test" {\n'
                '"""\n'
                '    return q == \'"\' && raw.len() > 0 && triple.len() > 0\n'
                '}\n'
                'test "inline alpha check" {\n    assert helper()\n}\n'
            ),
            "pkg/xb_worldgen/package.blood": 'Package { name: "xb_worldgen" }\n',
            "pkg/xb_worldgen/only_vanilla_tests.blood": (
                'namespace xb_worldgen\n'
                '@tag("vanilla")\n'
                'test "vanilla only case" {\n    assert true\n}\n'
            ),
            "pkg/xb_worldgen/gen_tests.blood": (
                'namespace xb_worldgen\n'
                'test "gen deterministic" (seed: u64, mut random: std.Tape) {\n    assert seed == seed\n}\n'
                'test "gen bounds" (\n    seed: u64,\n) {\n    assert seed == seed\n}\n'
            ),
            "pkg/xb_server/package.blood": 'Package { name: "xb_server" }\n',
            "pkg/xb_server/s1_tests.blood": (
                'namespace xb_server\n'
                'test "server one" {\n    assert true\n}\n'
            ),
            "pkg/xb_server/s2_tests.blood": (
                'namespace xb_server\n'
                'test "server two" {\n    assert true\n}\n'
            ),
            "pkg/xb_server/inline_srv.blood": (
                'namespace xb_server\n'
                'test "server inline" {\n    assert true\n}\n'
            ),
            "plugins/xb_demo/package.blood": 'Package { name: "xb_demo" }\n',
            "plugins/xb_demo/demo_tests.blood": (
                'namespace xb_demo\n'
                'test "demo hook" {\n    assert true\n}\n'
            ),
        }
        for rel, content in files.items():
            full = root / rel
            full.parent.mkdir(parents=True, exist_ok=True)
            full.write_text(content, encoding="utf-8")

        return [
            ("app_a.alpha one", "1:1", "apps/app_a/alpha_tests.blood"),
            ("app_a.alpha's two", "1:2", "apps/app_a/alpha_tests.blood"),
            ("app_a.inline alpha check", "1:3", "apps/app_a/main.blood"),
            ("xb_worldgen.gen deterministic", "2:1", "pkg/xb_worldgen/gen_tests.blood"),
            ("xb_worldgen.gen bounds", "2:2", "pkg/xb_worldgen/gen_tests.blood"),
            ("xb_server.server one", "3:1", "pkg/xb_server/s1_tests.blood"),
            ("xb_server.server two", "3:2", "pkg/xb_server/s2_tests.blood"),
            ("xb_server.server inline", "3:3", "pkg/xb_server/inline_srv.blood"),
            ("xb_demo.demo hook", "4:1", "plugins/xb_demo/demo_tests.blood"),
        ]

    def _write_fake_blood(self, script_path: Path, mode: str = "ok") -> None:
        code = f"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

mode = {mode!r}
args = sys.argv[1:]
if os.environ.get("BLOOD_TEST_ALL_REACHING"):
    sys.stderr.write("unexpected BLOOD_TEST_ALL_REACHING in child env\\n")
    raise SystemExit(91)
assert args[0] == "test", args
inv = json.loads(Path(os.environ["FAKE_INV_JSON"]).read_text(encoding="utf-8"))
if "--list" in args:
    sys.stdout.write(Path(os.environ["FAKE_INV_JSON"]).read_text(encoding="utf-8"))
    raise SystemExit(0)
if "--all-reaching" in args:
    sys.stderr.write("forbidden --all-reaching in cohort execution\\n")
    raise SystemExit(92)
if os.environ.get("BLOOD_NO_VERDICT_CACHE") != "1":
    sys.stderr.write("missing BLOOD_NO_VERDICT_CACHE=1\\n")
    raise SystemExit(93)
assert "--json" in args, args
assert "--skip-tag" in args and args[args.index("--skip-tag") + 1] == "vanilla"

selected = []
i = 0
while i < len(args):
    if args[i] == "-k":
        selected.append(args[i + 1])
        i += 2
    else:
        i += 1
json_idx = args.index("--json")
files = args[json_idx + 1 :]
assert files, "expected explicit file list after --json"

log_path = os.environ.get("FAKE_CALL_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(args) + "\\n")

if mode == "stderr_noise":
    sys.stderr.write("compiler notice: harmless stderr line\\n")

if selected:
    assert "--exact" in args, f"expected --exact with -k: {{args}}"
    by_name = {{c["name"]: c for c in inv["choices"]}}
    rows = []
    for name in selected:
        row = by_name[name]
        assert row["path"] in files, (row["path"], files)
        rows.append(row)
    scope = "Reaching"
else:
    assert "--exact" not in args, f"unexpected --exact without -k: {{args}}"
    for rel in files:
        assert rel.endswith("_tests.blood"), f"non-*_tests.blood in files mode: {{rel}}"
    rows = [c for c in inv["choices"] if c["path"] in set(files)]
    scope = "Local"

choices = []
for row in rows:
    choices.append({{
        "name": row["name"],
        "id": row["id"],
        "path": row["path"],
        "depth": 0,
        "reason": "Direct",
        "cone": "b" * 64,
        "tier": "Pure",
        "process": False,
        "engine": "native",
        "limit_ms": 90000,
        "first": 0,
        "cases": 3 if "deterministic" in row["name"] else 1,
        "widths": [],
        "tape": False,
        "fibers": False,
        "refusal": "",
        "observation": {{
            "engine": "native",
            "stop": "Complete",
            "ran": 3 if "deterministic" in row["name"] else 1,
            "budget_reached": False,
            "detail": "",
            "seed": None,
            "stdout": "",
            "stderr": "",
            "rerun": "",
            "original": "",
            "reduced": "",
            "confirmations": 0,
            "probes": 0,
            "probe_limit": 0,
            "steps": 0,
            "edges": 0,
            "milestones": 0,
            "corpus": 0,
            "events": 0,
            "history": [],
            "frames": [],
            "cutover": "",
        }},
        "cached": False,
        "replay_passed": False,
    }})

exclusions = []
refusals = []
refused = 0
skipped = 0
if mode == "hidden_skip" and choices:
    exclusions = [{{"name": choices[0]["name"], "why": "skipped"}}]
    skipped = 1
elif mode == "widened" and choices:
    extra = dict(choices[0])
    extra["name"] = "unexpected.widened"
    extra["id"] = "9:9"
    extra["depth"] = 1
    extra["reason"] = "TransitiveDef"
    choices.append(extra)
elif mode == "missing_one" and choices:
    choices.pop()
elif mode == "refusal":
    refusals = [{{"name": "bad", "why": "no matching tests"}}]
    refused = 1

out = {{
    "route": "query-v2",
    "scope": scope,
    "head": inv["head"],
    "generation": 1,
    "evaluated": inv["evaluated"],
    "target": inv["target"],
    "compiler_hash": inv["compiler_hash"],
    "source": "Default",
    "search_seconds": 0,
    "replay": "",
    "requested_engine": inv["requested_engine"],
    "release": inv["release"],
    "guard": inv["guard"],
    "sanitizer": inv["sanitizer"],
    "trace": False,
    "listing": False,
    "choices": choices,
    "exclusions": exclusions,
    "refusals": refusals,
    "listed": 0,
    "picked": len(choices),
    "executed": len(choices),
    "cached": 0,
    "passed": len(choices),
    "failed": 0,
    "skipped": skipped,
    "refused": refused,
    "omitted": 0,
    "ok": True,
    "exit_code": 0,
}}
sys.stdout.write(json.dumps(out))
"""
        script_path.write_text(code, encoding="utf-8")
        script_path.chmod(script_path.stat().st_mode | stat.S_IXUSR)

    def _run_cli(self, args: list[str], env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPT_PATH), *args],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def _run_full_partition_cycle(
        self,
        tmp_path: Path,
        *,
        partitions: int = 4,
        arch: str = "linux-x86_64",
        target: str = "x86_64-unknown-linux-gnu",
        git_sha: str = "a" * 40,
        selector_mode: str = "auto",
        server_max_tests: int = 1,
        other_max_tests: int = 2,
    ) -> tuple[Path, Path, Path, Path, list[list[str]]]:
        repo = tmp_path / "repo"
        repo.mkdir(parents=True, exist_ok=True)
        specs = self._create_fixture_repo(repo)
        inv_data = make_receipt(
            [make_choice(n, i, p, listing=True) for n, i, p in specs],
            listing=True,
            target=target,
        )
        fake_inv = tmp_path / "fake_inv.json"
        fake_inv.write_text(json.dumps(inv_data), encoding="utf-8")
        call_log = tmp_path / "calls.ndjson"
        call_log.write_text("", encoding="utf-8")

        env = dict(
            os.environ,
            FAKE_INV_JSON=str(fake_inv),
            FAKE_CALL_LOG=str(call_log),
            BLOOD_TEST_ALL_REACHING="1",
        )
        fake_ok = tmp_path / "fake_blood_ok"
        self._write_fake_blood(fake_ok, mode="stderr_noise")

        inv_out = tmp_path / "inventory.json"
        proc = self._run_cli(
            [
                "inventory",
                "--repo",
                str(repo),
                "--workspace",
                "--skip-tag",
                "vanilla",
                "--verify-source-coverage",
                "--blood-bin",
                str(fake_ok),
                "--out",
                str(inv_out),
            ],
            env=env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("skip_tag_only_files=1", proc.stdout)

        receipts_root = tmp_path / "receipts_root"
        receipts_root.mkdir()
        for p in range(1, partitions + 1):
            pdir = receipts_root / f"blood-test-receipts-{arch}-p{p}"
            proc = self._run_cli(
                [
                    "run-partition",
                    "--repo",
                    str(repo),
                    "--workspace",
                    "--skip-tag",
                    "vanilla",
                    "--verify-source-coverage",
                    "--partitions",
                    str(partitions),
                    "--partition",
                    str(p),
                    "--server-max-tests",
                    str(server_max_tests),
                    "--other-max-tests",
                    str(other_max_tests),
                    "--max-files",
                    "64",
                    "--selector-mode",
                    selector_mode,
                    "--arch",
                    arch,
                    "--git-sha",
                    git_sha,
                    "--blood-bin",
                    str(fake_ok),
                    "--out-dir",
                    str(pdir),
                    str(inv_out),
                ],
                env=env,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            self.assertEqual((pdir / "inventory.json").read_bytes(), inv_out.read_bytes())

        calls = [json.loads(line) for line in call_log.read_text(encoding="utf-8").splitlines() if line]
        return repo, inv_out, receipts_root, fake_ok, calls

    def test_lexer_scanner_and_source_coverage(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            specs = self._create_fixture_repo(root)
            inv = make_receipt([make_choice(n, i, p, listing=True) for n, i, p in specs], listing=True)
            _, entries = shards.parse_inventory_receipt(inv, repo_root=root, require_workspace=True)
            count, skip_only = shards.verify_source_coverage(root, entries, skip_tag="vanilla")
            self.assertEqual(count, len(specs))
            self.assertEqual(skip_only, ["pkg/xb_worldgen/only_vanilla_tests.blood"])

            dropped = dict(entries)
            del dropped["app_a.inline alpha check"]
            with self.assertRaisesRegex(ValueError, "source coverage mismatch"):
                shards.verify_source_coverage(root, dropped, skip_tag="vanilla")

    def test_file_atomic_balanced_packing_and_selector_modes(self) -> None:
        # 10 files x 10 tests with max_tests=45 -> k=3; balanced beats greedy [40, 40, 20].
        entries: dict[str, shards.InventoryEntry] = {}
        for f_idx in range(10):
            path = f"pkg/xb_core/f{f_idx:02d}_tests.blood"
            for t_idx in range(10):
                name = f"xb_core.f{f_idx:02d}_t{t_idx:02d}"
                entries[name] = shards.InventoryEntry(name=name, test_id=f"{f_idx}:{t_idx}", path=path)
        plan = shards.build_plan(entries, partitions=3, server_max_tests=150, other_max_tests=45, max_files=64)
        self.assertEqual(sorted(len(c.tests) for c in plan), [30, 30, 40])
        self.assertEqual({c.partition for c in plan}, {1, 2, 3})
        self.assertEqual(len({f for c in plan for f in c.files}), 10)
        for cohort in plan:
            self.assertEqual(cohort.selector_mode, "files")
            argv = shards.build_cohort_argv(cohort, blood_bin="blood", skip_tag="vanilla", offline=True)
            self.assertNotIn("-k", argv)
            self.assertNotIn("--exact", argv)
            self.assertNotIn("--all-reaching", argv)
            self.assertEqual(argv[argv.index("--json") + 1 :], list(cohort.files))

        # Single file > max_tests (but <= 450) stays atomic as a singleton cohort.
        big_entries = dict(entries)
        for t_idx in range(180):
            name = f"xb_server.big_{t_idx:03d}"
            big_entries[name] = shards.InventoryEntry(
                name=name, test_id=f"99:{t_idx}", path="pkg/xb_server/big_tests.blood"
            )
        for t_idx in range(10):
            name = f"xb_server.small_{t_idx:02d}"
            big_entries[name] = shards.InventoryEntry(
                name=name, test_id=f"100:{t_idx}", path="pkg/xb_server/small_tests.blood"
            )
        big_plan = shards.build_plan(big_entries, partitions=4, server_max_tests=150, other_max_tests=230)
        big_cohort = [c for c in big_plan if "pkg/xb_server/big_tests.blood" in c.files]
        self.assertEqual(len(big_cohort), 1)
        self.assertEqual(big_cohort[0].files, ("pkg/xb_server/big_tests.blood",))
        self.assertEqual(len(big_cohort[0].tests), 180)

        # Single file > 450 fails closed instead of splitting.
        too_big = {
            f"xb_server.x_{i:03d}": shards.InventoryEntry(
                name=f"xb_server.x_{i:03d}", test_id=f"1:{i}", path="pkg/xb_server/huge_tests.blood"
            )
            for i in range(451)
        }
        with self.assertRaisesRegex(ValueError, "hard limit 450"):
            shards.build_plan(too_big, partitions=2)

        # Mixed *_tests.blood and inline files segregate cleanly under auto; files mode refuses inline.
        mixed = {
            "xb_server.s1": shards.InventoryEntry("xb_server.s1", "1:1", "pkg/xb_server/s1_tests.blood"),
            "xb_server.s2": shards.InventoryEntry("xb_server.s2", "1:2", "pkg/xb_server/s2_tests.blood"),
            "xb_server.inl": shards.InventoryEntry("xb_server.inl", "1:3", "pkg/xb_server/runtime.blood"),
            "xb_core.c1": shards.InventoryEntry("xb_core.c1", "2:1", "pkg/xb_core/c1_tests.blood"),
            "xb_core.inl": shards.InventoryEntry("xb_core.inl", "2:2", "pkg/xb_core/helper.blood"),
        }
        auto_plan = shards.build_plan(mixed, partitions=4, server_max_tests=1, other_max_tests=10)
        by_id = {c.cohort_id: c for c in auto_plan}
        self.assertEqual(by_id["server-01"].selector_mode, "files")
        self.assertEqual(by_id["server-02"].selector_mode, "files")
        self.assertEqual(by_id["server-inline-01"].selector_mode, "exact-k")
        self.assertEqual(by_id["other-inline-01"].selector_mode, "exact-k")
        self.assertEqual(by_id["core-01"].selector_mode, "files")
        # server-inline-01 shares a partition with one of the server cohorts.
        srv_parts = {by_id["server-01"].partition, by_id["server-02"].partition}
        self.assertIn(by_id["server-inline-01"].partition, srv_parts)
        self.assertNotIn(by_id["core-01"].partition, srv_parts)
        self.assertNotIn(by_id["other-inline-01"].partition, srv_parts)

        # files mode refuses non-*_tests.blood inline files.
        with self.assertRaisesRegex(ValueError, "refuses .* non-\\*_tests\\.blood"):
            shards.build_plan(mixed, partitions=4, selector_mode="files")

        # exact-k mode forces --exact -k on every cohort.
        exact_plan = shards.build_plan(mixed, partitions=4, selector_mode="exact-k")
        for cohort in exact_plan:
            self.assertEqual(cohort.selector_mode, "exact-k")
            argv = shards.build_cohort_argv(cohort, blood_bin="blood", skip_tag="vanilla", offline=False)
            self.assertIn("--exact", argv)
            self.assertIn("-k", argv)
            self.assertNotIn("--all-reaching", argv)

        # Determinism and partition overflow / inline-only / N=1,2 edge cases.
        self.assertEqual(auto_plan, shards.build_plan(mixed, partitions=4, server_max_tests=1, other_max_tests=10))
        for n_parts in (1, 2, 3, 10):
            p_out = shards.build_plan(mixed, partitions=n_parts, server_max_tests=1, other_max_tests=1)
            self.assertEqual(sorted(t for c in p_out for t in c.tests), sorted(mixed))
            self.assertEqual(len({f for c in p_out for f in c.files}), len({e.path for e in mixed.values()}))

        inline_only_srv = {
            "xb_server.inl1": shards.InventoryEntry("xb_server.inl1", "1:1", "pkg/xb_server/a.blood"),
            "xb_core.c1": shards.InventoryEntry("xb_core.c1", "2:1", "pkg/xb_core/c_tests.blood"),
        }
        inl_plan = shards.build_plan(inline_only_srv, partitions=2)
        self.assertEqual(sorted(t for c in inl_plan for t in c.tests), sorted(inline_only_srv))

    def test_receipt_validation_and_path_guards(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            specs = self._create_fixture_repo(root)
            inv = make_receipt([make_choice(n, i, p, listing=True) for n, i, p in specs], listing=True)
            profile, entries = shards.parse_inventory_receipt(inv, repo_root=root, require_workspace=True)
            good_rows = [make_choice(n, i, p, listing=False, cases=2) for n, i, p in specs]

            self.assertEqual(
                shards.verify_exact_union(profile, entries, [("all", make_receipt(good_rows))], repo_root=root),
                1,
            )

            with self.assertRaisesRegex(ValueError, "expected listing=False"):
                shards.verify_exact_union(profile, entries, [("list", inv)], repo_root=root)

            with self.assertRaisesRegex(ValueError, "1 missing"):
                shards.verify_exact_union(
                    profile, entries, [("partial", make_receipt(good_rows[:-1]))], repo_root=root
                )

            with self.assertRaisesRegex(ValueError, "duplicate or unexpected"):
                shards.verify_exact_union(
                    profile,
                    entries,
                    [("r1", make_receipt(good_rows)), ("r2", make_receipt([good_rows[0]]))],
                    repo_root=root,
                )

            for mutate, pattern in [
                (lambda d: d.update(skipped=1), "non-zero skipped"),
                (lambda d: d.update(refused=1), "non-zero refused"),
                (lambda d: d.update(omitted=1), "non-zero omitted"),
                (lambda d: d.update(cached=1), "non-zero cached"),
                (lambda d: d.update(failed=1), "non-zero failed"),
                (lambda d: d.update(exclusions=[{"name": "x", "why": "skip"}]), "exclusions"),
                (lambda d: d.update(refusals=[{"name": "x", "why": "refused"}]), "refusals"),
                (lambda d: d.update(compiler_hash="d" * 64), "profile mismatch"),
                (lambda d: d.update(evaluated="2" * 64), "head/evaluated"),
                (lambda d: d.update(passed=True), "passed="),
                (lambda d: d["choices"][0].update(cached=True), "cached test"),
                (lambda d: d["choices"][0].update(refusal="blocked"), "refused test"),
                (lambda d: d["choices"][0].update(depth=1, reason="TransitiveDef"), "widened test depth"),
                (lambda d: d["choices"][0].update(id="99:99"), "id changed"),
                (lambda d: d["choices"][0]["observation"].update(stop="Timeout"), "incomplete test"),
                (lambda d: d["choices"][0]["observation"].update(budget_reached=True), "budget reached"),
                (lambda d: d["choices"][0]["observation"].update(engine="vm"), "engine mismatch"),
                (lambda d: d["choices"][0]["observation"].update(ran=1), "observation ran="),
            ]:
                bad = make_receipt(copy.deepcopy(good_rows))
                mutate(bad)
                with self.subTest(pattern=pattern):
                    with self.assertRaisesRegex(ValueError, pattern):
                        shards.verify_exact_union(profile, entries, [("bad", bad)], repo_root=root)

            with self.assertRaisesRegex(ValueError, "duplicate JSON object key"):
                shards.load_json_bytes(b'{"ok": true, "ok": false}')

            for bad_path in ("../escape.blood", "/etc/passwd.blood", "pkg/a\\b.blood", "-flag.blood"):
                with self.assertRaises(ValueError):
                    shards.validate_rel_blood_path(bad_path, repo_root=root)
            with self.assertRaises(ValueError):
                shards.validate_test_name("-k")
            with self.assertRaises(ValueError):
                shards.validate_skip_tag("--all-reaching")

            link_path = root / "pkg/xb_server/link_tests.blood"
            link_path.symlink_to(root / "pkg/xb_server/s1_tests.blood")
            with self.assertRaisesRegex(ValueError, "symlink"):
                shards.validate_rel_blood_path("pkg/xb_server/link_tests.blood", repo_root=root)

            dir_link = root / "pkg/xb_link"
            dir_link.symlink_to(root / "pkg/xb_server")
            with self.assertRaisesRegex(ValueError, "symlink"):
                shards.validate_rel_blood_path("pkg/xb_link/s1_tests.blood", repo_root=root)

    def test_multi_partition_end_to_end_both_arches_and_exact_k(self) -> None:
        for arch, target, selector_mode in (
            ("linux-x86_64", "x86_64-unknown-linux-gnu", "auto"),
            ("linux-arm64", "aarch64-unknown-linux-gnu", "auto"),
            ("linux-x86_64", "x86_64-unknown-linux-gnu", "exact-k"),
        ):
            with self.subTest(arch=arch, selector_mode=selector_mode):
                with tempfile.TemporaryDirectory() as tmp:
                    tmp_path = Path(tmp)
                    git_sha = "f" * 40
                    repo, _, receipts_root, _, calls = self._run_full_partition_cycle(
                        tmp_path,
                        partitions=4,
                        arch=arch,
                        target=target,
                        git_sha=git_sha,
                        selector_mode=selector_mode,
                    )
                    # Verify selector flags actually sent to blood subprocesses.
                    self.assertTrue(calls)
                    for argv in calls:
                        self.assertNotIn("--all-reaching", argv)
                        files = argv[argv.index("--json") + 1 :]
                        if selector_mode == "exact-k":
                            self.assertIn("--exact", argv)
                            self.assertIn("-k", argv)
                        elif all(f.endswith("_tests.blood") for f in files):
                            self.assertNotIn("-k", argv)
                            self.assertNotIn("--exact", argv)
                        else:
                            self.assertIn("--exact", argv)
                            self.assertIn("-k", argv)

                    proc = self._run_cli(
                        [
                            "verify-partitions",
                            "--repo",
                            str(repo),
                            "--workspace",
                            "--skip-tag",
                            "vanilla",
                            "--verify-source-coverage",
                            "--partitions",
                            "4",
                            "--server-max-tests",
                            "1",
                            "--other-max-tests",
                            "2",
                            "--max-files",
                            "64",
                            "--selector-mode",
                            selector_mode,
                            "--expected-arch",
                            arch,
                            "--expected-git-sha",
                            git_sha,
                            "--receipts-root",
                            str(receipts_root),
                        ]
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
                    self.assertIn("verified exact union of 9 unique fresh pass(es)", proc.stdout)

    def test_verify_partitions_fail_closed_matrix(self) -> None:
        git_sha = "a" * 40
        base_verify = [
            "verify-partitions",
            "--workspace",
            "--skip-tag",
            "vanilla",
            "--verify-source-coverage",
            "--partitions",
            "4",
            "--server-max-tests",
            "1",
            "--other-max-tests",
            "2",
            "--max-files",
            "64",
            "--selector-mode",
            "auto",
            "--expected-arch",
            "linux-x86_64",
            "--expected-git-sha",
            git_sha,
        ]

        def setup_valid(tmp_path: Path) -> tuple[Path, Path, list[Path]]:
            repo, _, root, _, _ = self._run_full_partition_cycle(
                tmp_path, partitions=4, arch="linux-x86_64", target="x86_64-unknown-linux-gnu", git_sha=git_sha
            )
            pdirs = sorted(root.iterdir(), key=lambda p: p.name)
            return repo, root, pdirs

        cases = []

        def missing_part(root: Path, pdirs: list[Path]) -> None:
            shutil.rmtree(pdirs[-1])

        def duplicate_part(root: Path, pdirs: list[Path]) -> None:
            m = json.loads((pdirs[1] / "partition.json").read_text(encoding="utf-8"))
            m["partition"] = 1
            (pdirs[1] / "partition.json").write_text(json.dumps(m), encoding="utf-8")

        def extra_part(root: Path, pdirs: list[Path]) -> None:
            extra = root / "extra-p5"
            shutil.copytree(pdirs[0], extra)
            m = json.loads((extra / "partition.json").read_text(encoding="utf-8"))
            m["partition"] = 5
            (extra / "partition.json").write_text(json.dumps(m), encoding="utf-8")

        def partial_receipt_deleted(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            r.unlink()

        def extra_receipt_file(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            shutil.copyfile(r, pdirs[0] / "receipts" / "stray.json")

        def unexpected_root_file(root: Path, pdirs: list[Path]) -> None:
            (root / "notes.txt").write_text("oops", encoding="utf-8")

        def unexpected_part_file(root: Path, pdirs: list[Path]) -> None:
            (pdirs[0] / "extra.json").write_text("{}", encoding="utf-8")

        def missing_test_in_receipt(root: Path, pdirs: list[Path]) -> None:
            target = next(p for p in pdirs if any(len(json.loads(r.read_text())["choices"]) >= 2 for r in (p / "receipts").glob("*.json")))
            r = next(r for r in (target / "receipts").glob("*.json") if len(json.loads(r.read_text())["choices"]) >= 2)

            def drop_one(d: dict) -> None:
                d["choices"].pop()
                d["picked"] = len(d["choices"])
                d["executed"] = len(d["choices"])
                d["passed"] = len(d["choices"])

            _update_receipt(r, drop_one)

        def dup_test_across_partitions(root: Path, pdirs: list[Path]) -> None:
            r0 = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            r1 = sorted((pdirs[1] / "receipts").glob("*.json"))[0]
            stolen = json.loads(r0.read_text(encoding="utf-8"))["choices"][0]

            def add_dup(d: dict) -> None:
                d["choices"].append(stolen)
                d["picked"] = len(d["choices"])
                d["executed"] = len(d["choices"])
                d["passed"] = len(d["choices"])

            _update_receipt(r1, add_dup)

        def changed_test_id(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d["choices"][0].update(id="999:999"))

        def changed_test_path(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d["choices"][0].update(path="pkg/xb_server/s2_tests.blood"))

        def swapped_cohort_receipts(root: Path, pdirs: list[Path]) -> None:
            r0 = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            r1 = sorted((pdirs[1] / "receipts").glob("*.json"))[0]
            b0, b1 = r0.read_bytes(), r1.read_bytes()
            r0.write_bytes(b1)
            r1.write_bytes(b0)

        def listing_receipt_substituted(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            inv = json.loads((pdirs[0] / "inventory.json").read_text(encoding="utf-8"))
            orig_names = {c["name"] for c in json.loads(r.read_text(encoding="utf-8"))["choices"]}
            sub = [c for c in inv["choices"] if c["name"] in orig_names]
            bad = make_receipt(sub, listing=True, head=inv["head"], compiler_hash=inv["compiler_hash"], target=inv["target"])
            r.write_text(json.dumps(bad), encoding="utf-8")

        def wrong_git_sha(root: Path, pdirs: list[Path]) -> None:
            m = json.loads((pdirs[0] / "partition.json").read_text(encoding="utf-8"))
            m["git_sha"] = "b" * 40
            (pdirs[0] / "partition.json").write_text(json.dumps(m), encoding="utf-8")

        def wrong_arch(root: Path, pdirs: list[Path]) -> None:
            m = json.loads((pdirs[0] / "partition.json").read_text(encoding="utf-8"))
            m["arch"] = "linux-arm64"
            (pdirs[0] / "partition.json").write_text(json.dumps(m), encoding="utf-8")

        def mismatched_head_across_partitions(root: Path, pdirs: list[Path]) -> None:
            _update_receipt(pdirs[1] / "inventory.json", lambda d: d.update(head="2" * 64, evaluated="2" * 64))
            _recompute_sha_in_meta(pdirs[1])
            for r in (pdirs[1] / "receipts").glob("*.json"):
                _update_receipt(r, lambda d: d.update(head="2" * 64, evaluated="2" * 64))

        def mismatched_compiler_hash(root: Path, pdirs: list[Path]) -> None:
            _update_receipt(pdirs[1] / "inventory.json", lambda d: d.update(compiler_hash="d" * 64))
            _recompute_sha_in_meta(pdirs[1])
            for r in (pdirs[1] / "receipts").glob("*.json"):
                _update_receipt(r, lambda d: d.update(compiler_hash="d" * 64))

        def widened_receipt(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d["choices"][0].update(depth=1, reason="TransitiveDef"))

        def cached_receipt(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d["choices"][0].update(cached=True))

        def skipped_receipt(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d.update(skipped=1))

        def refused_receipt(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d.update(refused=1))

        def incomplete_receipt(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d["choices"][0]["observation"].update(stop="Timeout"))

        def receipt_head_mismatch(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d.update(head="2" * 64, evaluated="2" * 64))

        def receipt_compiler_hash_mismatch(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            _update_receipt(r, lambda d: d.update(compiler_hash="d" * 64))

        def tampered_inv_sha(root: Path, pdirs: list[Path]) -> None:
            _update_receipt(pdirs[0] / "inventory.json", lambda d: d.update(generation=2))

        def symlinked_receipt(root: Path, pdirs: list[Path]) -> None:
            r = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
            real = root.parent / f"real_{r.name}"
            shutil.move(str(r), str(real))
            r.symlink_to(real)

        def symlinked_inventory(root: Path, pdirs: list[Path]) -> None:
            inv = pdirs[0] / "inventory.json"
            real = root.parent / "real_inventory.json"
            shutil.move(str(inv), str(real))
            inv.symlink_to(real)

        def symlinked_part_dir(root: Path, pdirs: list[Path]) -> None:
            real = root.parent / "real_pdir"
            shutil.move(str(pdirs[0]), str(real))
            pdirs[0].symlink_to(real)

        cases.extend(
            [
                ("missing_part", missing_part, "missing="),
                ("duplicate_part", duplicate_part, "duplicate partition"),
                ("extra_part", extra_part, "invalid partition="),
                ("partial_receipt_deleted", partial_receipt_deleted, "do not match metadata"),
                ("extra_receipt_file", extra_receipt_file, "do not match metadata"),
                ("unexpected_root_file", unexpected_root_file, "unexpected non-directory"),
                ("unexpected_part_file", unexpected_part_file, "unexpected directory layout"),
                ("missing_test_in_receipt", missing_test_in_receipt, "missing test result"),
                ("dup_test_across_partitions", dup_test_across_partitions, "duplicate or unexpected"),
                ("changed_test_id", changed_test_id, "id changed"),
                ("changed_test_path", changed_test_path, "path changed"),
                ("swapped_cohort_receipts", swapped_cohort_receipts, "unexpected|missing|id changed|path changed"),
                ("listing_receipt_substituted", listing_receipt_substituted, "expected listing=False"),
                ("wrong_git_sha", wrong_git_sha, "git_sha mismatch"),
                ("wrong_arch", wrong_arch, "arch mismatch"),
                ("mismatched_head_across_partitions", mismatched_head_across_partitions, "inventory profile differs"),
                ("mismatched_compiler_hash", mismatched_compiler_hash, "inventory profile differs"),
                ("receipt_head_mismatch", receipt_head_mismatch, "profile mismatch"),
                ("receipt_compiler_hash_mismatch", receipt_compiler_hash_mismatch, "profile mismatch"),
                ("widened_receipt", widened_receipt, "widened test depth"),
                ("cached_receipt", cached_receipt, "cached test"),
                ("skipped_receipt", skipped_receipt, "non-zero skipped"),
                ("refused_receipt", refused_receipt, "non-zero refused"),
                ("incomplete_receipt", incomplete_receipt, "incomplete test"),
                ("tampered_inv_sha", tampered_inv_sha, "sha256 mismatch"),
                ("symlinked_receipt", symlinked_receipt, "symlink refused"),
                ("symlinked_inventory", symlinked_inventory, "symlink refused"),
                ("symlinked_part_dir", symlinked_part_dir, "symlink refused"),
            ]
        )

        with tempfile.TemporaryDirectory() as base_tmp:
            repo, root_template, _ = setup_valid(Path(base_tmp))
            for name, mutate, pattern in cases:
                with self.subTest(case=name):
                    with tempfile.TemporaryDirectory() as tmp:
                        root = Path(tmp) / "receipts_root"
                        shutil.copytree(root_template, root)
                        pdirs = sorted(root.iterdir(), key=lambda p: p.name)
                        mutate(root, pdirs)
                        proc = self._run_cli([*base_verify, "--repo", str(repo), "--receipts-root", str(root)])
                        self.assertNotEqual(proc.returncode, 0, f"{name} unexpectedly succeeded")
                        self.assertRegex(proc.stderr, pattern)

            # Target triple mismatch (x86_64 receipts submitted as linux-arm64) must fail closed.
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp) / "receipts_root"
                shutil.copytree(root_template, root)
                for pdir in root.iterdir():
                    m = json.loads((pdir / "partition.json").read_text(encoding="utf-8"))
                    m["arch"] = "linux-arm64"
                    (pdir / "partition.json").write_text(json.dumps(m), encoding="utf-8")
                proc = self._run_cli(
                    [
                        *base_verify[: base_verify.index("--expected-arch") + 1],
                        "linux-arm64",
                        "--expected-git-sha",
                        git_sha,
                        "--repo",
                        str(repo),
                        "--receipts-root",
                        str(root),
                    ]
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("target triple", proc.stderr)

            # Blank --expected-git-sha is rejected rather than matching empty git_sha.
            proc = self._run_cli(
                [
                    *base_verify[:-1],
                    "",
                    "--repo",
                    str(repo),
                    "--receipts-root",
                    str(root_template),
                ]
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("must not be empty", proc.stderr)

            # Warm vs cold BLOOD_DB across partitions: differing generation, choices
            # JSON order, and store-local IDs PASS when each partition's receipts match
            # its own inventory.json IDs and profile/arch/git_sha/(name, path) agree.
            def rekey_partition_store(pdir: Path, generation: int, prefix: str, *, reverse: bool) -> dict[str, str]:
                id_map: dict[str, str] = {}

                def mutate_inv(d: dict) -> None:
                    d["generation"] = generation
                    if reverse:
                        d["choices"] = list(reversed(d["choices"]))
                    for row in d["choices"]:
                        new_id = f"{prefix}:{row['id'].split(':', 1)[-1]}"
                        id_map[row["name"]] = new_id
                        row["id"] = new_id

                _update_receipt(pdir / "inventory.json", mutate_inv)
                _recompute_sha_in_meta(pdir)
                for r in (pdir / "receipts").glob("*.json"):
                    def mutate_rec(d: dict) -> None:
                        d["generation"] = generation
                        for row in d["choices"]:
                            row["id"] = id_map[row["name"]]

                    _update_receipt(r, mutate_rec)
                return id_map

            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp) / "receipts_root"
                shutil.copytree(root_template, root)
                pdirs = sorted(root.iterdir(), key=lambda p: p.name)
                id_maps = [
                    rekey_partition_store(pdir, generation=idx + 1, prefix=str(100 + idx), reverse=(idx % 2 == 1))
                    for idx, pdir in enumerate(pdirs)
                ]
                proc = self._run_cli([*base_verify, "--repo", str(repo), "--receipts-root", str(root)])
                self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
                self.assertIn("verified exact union of 9 unique fresh pass(es)", proc.stdout)

                # Receipt ID matching ANOTHER partition's inventory.json (not its own) MUST fail.
                r0 = sorted((pdirs[0] / "receipts").glob("*.json"))[0]
                _update_receipt(
                    r0,
                    lambda d: d["choices"][0].update(id=id_maps[1][d["choices"][0]["name"]]),
                )
                proc = self._run_cli([*base_verify, "--repo", str(repo), "--receipts-root", str(root)])
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("id changed", proc.stderr)

            # Differing (name, path) map across partitions MUST fail even with valid SHA.
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp) / "receipts_root"
                shutil.copytree(root_template, root)
                pdirs = sorted(root.iterdir(), key=lambda p: p.name)

                def mutate_path(d: dict) -> None:
                    for row in d["choices"]:
                        if row["name"] == "xb_server.server one":
                            row["path"] = "pkg/xb_server/s2_tests.blood"

                _update_receipt(pdirs[1] / "inventory.json", mutate_path)
                _recompute_sha_in_meta(pdirs[1])
                proc = self._run_cli([*base_verify, "--repo", str(repo), "--receipts-root", str(root)])
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("(name, path) map differs", proc.stderr)

    def test_run_partition_negative_modes_and_run_all_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo = tmp_path / "repo"
            repo.mkdir()
            specs = self._create_fixture_repo(repo)
            inv_data = make_receipt([make_choice(n, i, p, listing=True) for n, i, p in specs], listing=True)
            inv_out = tmp_path / "inventory.json"
            inv_out.write_text(json.dumps(inv_data), encoding="utf-8")
            env = dict(os.environ, FAKE_INV_JSON=str(inv_out), BLOOD_TEST_ALL_REACHING="1")
            fake_ok = tmp_path / "fake_blood_ok"
            self._write_fake_blood(fake_ok, mode="stderr_noise")

            # Mismatched --arch fails before running cohorts.
            bad_arch_dir = tmp_path / "bad_arch"
            proc = self._run_cli(
                [
                    "run-partition",
                    "--repo",
                    str(repo),
                    "--workspace",
                    "--partitions",
                    "4",
                    "--partition",
                    "1",
                    "--arch",
                    "linux-arm64",
                    "--blood-bin",
                    str(fake_ok),
                    "--out-dir",
                    str(bad_arch_dir),
                    str(inv_out),
                ],
                env=env,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("target triple", proc.stderr)
            self.assertFalse((bad_arch_dir / "partition.json").exists())

            # Negative fake blood modes fail closed without writing partition.json.
            for mode in ("hidden_skip", "widened", "missing_one", "refusal"):
                bad_bin = tmp_path / f"fake_blood_{mode}"
                self._write_fake_blood(bad_bin, mode=mode)
                bad_dir = tmp_path / f"part_{mode}"
                proc = self._run_cli(
                    [
                        "run-partition",
                        "--repo",
                        str(repo),
                        "--workspace",
                        "--partitions",
                        "4",
                        "--partition",
                        "1",
                        "--server-max-tests",
                        "1",
                        "--other-max-tests",
                        "2",
                        "--blood-bin",
                        str(bad_bin),
                        "--out-dir",
                        str(bad_dir),
                        str(inv_out),
                    ],
                    env=env,
                )
                with self.subTest(mode=mode):
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertFalse((bad_dir / "partition.json").exists())

            # Non-empty output directory is refused.
            non_empty = tmp_path / "non_empty"
            non_empty.mkdir()
            (non_empty / "stale.json").write_text("{}", encoding="utf-8")
            proc = self._run_cli(
                [
                    "run-partition",
                    "--repo",
                    str(repo),
                    "--workspace",
                    "--partitions",
                    "4",
                    "--partition",
                    "1",
                    "--blood-bin",
                    str(fake_ok),
                    "--out-dir",
                    str(non_empty),
                    str(inv_out),
                ],
                env=env,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("not empty", proc.stderr)

            # plan + run-all + check end-to-end reuse the same cohort and union logic.
            plan_out = tmp_path / "plan.json"
            proc = self._run_cli(
                [
                    "plan",
                    "--repo",
                    str(repo),
                    "--workspace",
                    "--partitions",
                    "4",
                    "--server-max-tests",
                    "1",
                    "--other-max-tests",
                    "2",
                    "--out",
                    str(plan_out),
                    str(inv_out),
                ],
                env=env,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            plan_data = json.loads(plan_out.read_text(encoding="utf-8"))
            self.assertEqual(plan_data["total_tests"], 9)
            self.assertEqual(plan_data["partitions"], 4)

            all_dir = tmp_path / "run_all"
            proc = self._run_cli(
                [
                    "run-all",
                    "--repo",
                    str(repo),
                    "--workspace",
                    "--verify-source-coverage",
                    "--partitions",
                    "4",
                    "--server-max-tests",
                    "1",
                    "--other-max-tests",
                    "2",
                    "--blood-bin",
                    str(fake_ok),
                    "--out-dir",
                    str(all_dir),
                    str(inv_out),
                ],
                env=env,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            receipts = sorted(str(p) for p in all_dir.glob("*.json") if p.name != "summary.json")
            proc = self._run_cli(
                [
                    "check",
                    "--repo",
                    str(repo),
                    "--workspace",
                    "--verify-source-coverage",
                    str(inv_out),
                    *receipts,
                ],
                env=env,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)

    def test_repo_source_scanner_and_plan_parse_only(self) -> None:
        files = shards.discover_workspace_blood_files(REPO_ROOT)
        self.assertGreater(len(files), 1000)
        entries: dict[str, shards.InventoryEntry] = {}
        total_van = 0
        van_only: list[str] = []
        seq = 0
        for rel in files:
            decls = shards.scan_blood_test_decls((REPO_ROOT / rel).read_text(encoding="utf-8"))
            if not decls:
                continue
            src = 0
            van = 0
            for _, name, tags in decls:
                if "vanilla" in tags:
                    van += 1
                    continue
                src += 1
                seq += 1
                key = f"{rel}::{seq}:{name}"
                entries[key] = shards.InventoryEntry(name=key, test_id=f"1:{seq}", path=rel)
            total_van += van
            if src == 0 and van > 0:
                van_only.append(rel)
        self.assertGreater(len(entries), 2500)
        self.assertGreater(total_van, 0)
        self.assertIn("pkg/xb_worldgen/bubble_column_tests.blood", van_only)

        cohorts = shards.build_plan(entries, partitions=10)
        self.assertEqual(sorted(t for c in cohorts for t in c.tests), sorted(entries))
        self.assertEqual(len({f for c in cohorts for f in c.files}), len({e.path for e in entries.values()}))
        self.assertEqual(len({c.partition for c in cohorts}), 10)


if __name__ == "__main__":
    unittest.main()
