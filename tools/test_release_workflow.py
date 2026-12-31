#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Offline workflow, shell, and policy regression tests for .github/workflows/release.yml.

Parses release.yml directly and executes its extracted Linux Bash steps and
inline Python helpers against synthetic temporary fixtures (no network, no live
GitHub writes, no compiler builds, no local paths or private identifiers).
"""

from __future__ import annotations

import json
import hashlib
import os
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import textwrap
from typing import Any
import unittest

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "release.yml"
CI_WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"
ARM64_ACCEPTANCE_WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "arm64-native-acceptance.yml"
PROVIDER_SCRIPT_PATH = REPO_ROOT / "tools" / "build_linux_awslc.sh"
VALID_SHA = "0123456789abcdef0123456789abcdef01234567"
OTHER_SHA = "fedcba9876543210fedcba9876543210fedcba98"
MAIN_REF = "refs/heads/main"


class _GhaExprError(AssertionError):
    pass


def _tokenize_gha_expr(expr: str) -> list[tuple[str, Any]]:
    tokens: list[tuple[str, Any]] = []
    i = 0
    n = len(expr)
    while i < n:
        ch = expr[i]
        if ch.isspace():
            i += 1
            continue
        if expr.startswith(("&&", "||", "==", "!="), i):
            tokens.append(("OP", expr[i : i + 2]))
            i += 2
            continue
        if ch in "()!":
            tokens.append((ch, ch))
            i += 1
            continue
        if ch == "'":
            i += 1
            buf: list[str] = []
            while i < n:
                if expr[i] == "'":
                    if i + 1 < n and expr[i + 1] == "'":
                        buf.append("'")
                        i += 2
                        continue
                    i += 1
                    break
                buf.append(expr[i])
                i += 1
            else:
                raise _GhaExprError(f"unterminated string in expression: {expr!r}")
            tokens.append(("STR", "".join(buf)))
            continue
        if ch.isalpha() or ch == "_":
            j = i
            while j < n and (expr[j].isalnum() or expr[j] in "._-"):
                j += 1
            word = expr[i:j]
            if word == "true":
                tokens.append(("BOOL", True))
            elif word == "false":
                tokens.append(("BOOL", False))
            else:
                tokens.append(("IDENT", word))
            i = j
            continue
        raise _GhaExprError(f"unexpected character {ch!r} at {i} in {expr!r}")
    return tokens


def _eval_gha_expr(expr: str, ctx: dict[str, Any]) -> bool:
    tokens = _tokenize_gha_expr(expr)
    pos = 0

    def peek() -> tuple[str, Any] | None:
        return tokens[pos] if pos < len(tokens) else None

    def consume() -> tuple[str, Any]:
        nonlocal pos
        tok = tokens[pos]
        pos += 1
        return tok

    def lookup(name: str) -> Any:
        cur: Any = ctx
        for part in name.split("."):
            if not isinstance(cur, dict) or part not in cur:
                raise _GhaExprError(f"unknown context path {name!r}")
            cur = cur[part]
        return cur

    def gha_eq(left: Any, right: Any) -> bool:
        if isinstance(left, str) and isinstance(right, str):
            return left.casefold() == right.casefold()
        return type(left) is type(right) and left == right

    def parse_or() -> Any:
        val = parse_and()
        while (tok := peek()) is not None and tok == ("OP", "||"):
            consume()
            rhs = parse_and()
            val = bool(val) or bool(rhs)
        return val

    def parse_and() -> Any:
        val = parse_cmp()
        while (tok := peek()) is not None and tok == ("OP", "&&"):
            consume()
            rhs = parse_cmp()
            val = bool(val) and bool(rhs)
        return val

    def parse_cmp() -> Any:
        val = parse_unary()
        while (tok := peek()) is not None and tok[0] == "OP" and tok[1] in ("==", "!="):
            op = consume()[1]
            rhs = parse_unary()
            val = gha_eq(val, rhs) if op == "==" else not gha_eq(val, rhs)
        return val

    def parse_unary() -> Any:
        tok = peek()
        if tok == ("!", "!"):
            consume()
            return not bool(parse_unary())
        if tok == ("(", "("):
            consume()
            val = parse_or()
            if peek() != (")", ")"):
                raise _GhaExprError(f"missing ')' in {expr!r}")
            consume()
            return val
        if tok is None:
            raise _GhaExprError(f"unexpected end of expression: {expr!r}")
        kind, value = consume()
        if kind in ("STR", "BOOL"):
            return value
        if kind == "IDENT":
            return lookup(value)
        raise _GhaExprError(f"unexpected token {tok!r} in {expr!r}")

    result = parse_or()
    if pos != len(tokens):
        raise _GhaExprError(f"trailing tokens in {expr!r}: {tokens[pos:]!r}")
    return bool(result)


def _eval_job_if(job: dict[str, Any], ctx: dict[str, Any]) -> bool:
    """Evaluate a job's `if:` with GitHub Actions' implicit success() check."""
    needs_ids = job.get("needs", [])
    if isinstance(needs_ids, str):
        needs_ids = [needs_ids]
    implicit_success = all(
        ctx.get("needs", {}).get(nid, {}).get("result") == "success"
        for nid in needs_ids
    )
    if "if" not in job:
        return implicit_success
    expr = str(job["if"])
    if any(fn in expr for fn in ("always(", "failure(", "cancelled(", "success(")):
        raise _GhaExprError(f"unsupported status function in {expr!r}")
    return implicit_success and _eval_gha_expr(expr, ctx)


def _write_gh_stub(fake_bin: Path, cfg_path: Path, calls_log: Path) -> None:
    stub = (
        f"#!{sys.executable}\n"
        "import json, sys\n"
        f"cfg = json.load(open({str(cfg_path)!r}, 'r', encoding='utf-8'))\n"
        f"with open({str(calls_log)!r}, 'a', encoding='utf-8') as lf:\n"
        "    lf.write(json.dumps(sys.argv[1:]) + '\\n')\n"
        "args = sys.argv[1:]\n"
        "if args and args[0] == 'api':\n"
        "    if '--include' in args:\n"
        "        idx = args.index('--include') + 1\n"
        "        url = args[idx]\n"
        "        resp = cfg.get('include', {}).get(url)\n"
        "        if resp is None:\n"
        "            sys.stderr.write(f'unexpected include url: {url}\\n')\n"
        "            sys.exit(99)\n"
        "        sys.stdout.write(resp['stdout'])\n"
        "        sys.stderr.write(resp.get('stderr', ''))\n"
        "        sys.exit(resp['rc'])\n"
        "    if '--paginate' in args and '--slurp' in args:\n"
        "        url = args[-1]\n"
        "        resp = cfg.get('paginate', {}).get(url)\n"
        "        if resp is None:\n"
        "            sys.stderr.write(f'unexpected paginate url: {url}\\n')\n"
        "            sys.exit(99)\n"
        "        sys.stdout.write(resp['stdout'])\n"
        "        sys.stderr.write(resp.get('stderr', ''))\n"
        "        sys.exit(resp['rc'])\n"
        "    if '--jq' in args:\n"
        "        jidx = args.index('--jq')\n"
        "        url = args[jidx - 1]\n"
        "        expr = args[jidx + 1]\n"
        "        key = f'{url}|{expr}'\n"
        "        resp = cfg.get('jq', {}).get(key)\n"
        "        if resp is None:\n"
        "            sys.stderr.write(f'unexpected jq call: {key}\\n')\n"
        "            sys.exit(99)\n"
        "        sys.stdout.write(resp['stdout'])\n"
        "        sys.stderr.write(resp.get('stderr', ''))\n"
        "        sys.exit(resp['rc'])\n"
        "if args[:2] == ['release', 'create']:\n"
        "    resp = cfg.get('release_create')\n"
        "    if resp is None:\n"
        "        sys.stderr.write('unexpected release create call\\n')\n"
        "        sys.exit(99)\n"
        "    sys.stdout.write(resp.get('stdout', ''))\n"
        "    sys.stderr.write(resp.get('stderr', ''))\n"
        "    sys.exit(resp['rc'])\n"
        "sys.stderr.write(f'unexpected gh invocation: {args!r}\\n')\n"
        "sys.exit(98)\n"
    )
    _write_exec(fake_bin / "gh", stub)


def _read_calls(calls_log: Path) -> list[list[str]]:
    if not calls_log.exists():
        return []
    return [json.loads(line) for line in calls_log.read_text(encoding="utf-8").splitlines() if line]

def _load_yaml_file(path: Path) -> dict[str, Any]:
    raw = path.read_text(encoding="utf-8")
    data = yaml.safe_load(raw)
    if not isinstance(data, dict):
        raise AssertionError(f"{path.name} did not parse to a mapping")
    return data


def _load_workflow() -> dict[str, Any]:
    return _load_yaml_file(WORKFLOW_PATH)


def _extract_bash_function(script_text: str, name: str) -> str:
    lines = script_text.splitlines()
    header = f"{name}() {{"
    start: int | None = None
    for idx, line in enumerate(lines):
        if line == header:
            if start is not None:
                raise AssertionError(f"duplicate bash function {name!r} in {PROVIDER_SCRIPT_PATH}")
            start = idx
    if start is None:
        raise AssertionError(f"bash function {name!r} not found in {PROVIDER_SCRIPT_PATH}")
    for idx in range(start + 1, len(lines)):
        if lines[idx] == "}":
            return "\n".join(lines[start : idx + 1]) + "\n"
    raise AssertionError(f"closing brace for bash function {name!r} not found in {PROVIDER_SCRIPT_PATH}")


def _find_step(wf: dict[str, Any], job_id: str, step_name_prefix: str) -> dict[str, Any]:
    steps = wf["jobs"][job_id]["steps"]
    for step in steps:
        if step.get("name", "").startswith(step_name_prefix):
            return step
    raise AssertionError(f"step starting with {step_name_prefix!r} not found in job {job_id!r}")


def _write_exec(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def _parse_kv(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k] = v
    return out


def _elf64_stub(machine: int, ei_class: int = 2, ei_data: int = 1) -> bytes:
    hdr = bytearray(20)
    hdr[0:4] = b"\x7fELF"
    hdr[4] = ei_class
    hdr[5] = ei_data
    struct.pack_into("<H", hdr, 18, machine)
    return bytes(hdr)


def _extract_inline_elf_python(script: str) -> str:
    marker = "python3 -c '\n"
    start = script.find(marker)
    if start < 0:
        raise AssertionError("inline ELF python block not found in verify step")
    body_start = start + len(marker)
    end_marker = "\n' \"$pkg_dir\" \"$EXPECTED_ELF_MACHINE\""
    end = script.find(end_marker, body_start)
    if end < 0:
        raise AssertionError("end of inline ELF python block not found")
    return textwrap.dedent(script[body_start:end])


class TestExtractedLinuxStepsBehavior(unittest.TestCase):
    def test_all_linux_run_steps_pass_bash_n(self) -> None:
        targets = (
            (WORKFLOW_PATH, ("build-and-stage", "publish-release")),
            (CI_WORKFLOW_PATH, ("hygiene-and-build", "test-shards", "verify-test-union", "ci-gate")),
            (ARM64_ACCEPTANCE_WORKFLOW_PATH, ("acceptance",)),
        )
        for path, job_ids in targets:
            wf = _load_yaml_file(path)
            for jid in job_ids:
                for step in wf["jobs"][jid]["steps"]:
                    run_text = step.get("run")
                    if not run_text:
                        continue
                    proc = subprocess.run(
                        ["bash", "-n"],
                        input=run_text,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(
                        proc.returncode,
                        0,
                        f"bash -n failed in {path.name} / {jid} / {step.get('name')}: {proc.stderr}",
                    )

    @classmethod
    def setUpClass(cls) -> None:
        cls.wf = _load_workflow()
        cls.ci_wf = _load_yaml_file(CI_WORKFLOW_PATH)
        cls.arm64_wf = _load_yaml_file(ARM64_ACCEPTANCE_WORKFLOW_PATH)
        cls.meta_script = _find_step(cls.wf, "build-and-stage", "Determine release version")["run"]
        cls.pub_meta_script = _find_step(cls.wf, "publish-release", "Compute release metadata")["run"]
        cls.overwrite_script = _find_step(
            cls.wf, "publish-release", "Refuse to overwrite existing GitHub Release"
        )["run"]
        cls.create_script = _find_step(
            cls.wf, "publish-release", "Create GitHub Release without updating an existing release"
        )["run"]
        cls.provider_step_script = _find_step(
            cls.wf, "build-and-stage", "Build portable Linux AWS-LC provider"
        )["run"]
        cls.ci_provider_step_script = _find_step(
            cls.ci_wf, "hygiene-and-build", "Build portable Linux AWS-LC provider"
        )["run"]
        cls.arm64_provider_step_script = _find_step(
            cls.arm64_wf, "acceptance", "Build portable Linux AWS-LC provider"
        )["run"]
        cls.sums_script = _find_step(cls.wf, "build-and-stage", "Verify SHA256SUMS")["run"]
        cls.portable_script = _find_step(cls.wf, "build-and-stage", "Check portable Linux candidates")["run"]
        cls.verify_script = _find_step(cls.wf, "build-and-stage", "Verify archived release bundle")["run"]
        cls.elf_py = _extract_inline_elf_python(cls.verify_script)

    def test_windows_job_condition_skips_full_and_requires_priority(self) -> None:
        win_job = self.wf["jobs"]["build-and-stage-windows"]
        cases = [
            ("priority_artifact_only", "priority", False, True),
            ("priority_publish", "priority", True, True),
            ("full_artifact_only_skipped", "full", False, False),
            ("full_publish_skipped", "full", True, False),
        ]
        for label, plugin_set, publish_release, want in cases:
            with self.subTest(case=label):
                ctx = {
                    "github": {"event_name": "workflow_dispatch", "ref": MAIN_REF},
                    "inputs": {"plugin_set": plugin_set, "publish_release": publish_release, "portable": True},
                    "needs": {},
                }
                self.assertEqual(_eval_job_if(win_job, ctx), want, label)

    def test_publish_job_condition_requires_main_inputs_and_both_platforms(self) -> None:
        pub_job = self.wf["jobs"]["publish-release"]
        base_ctx = {
            "github": {"event_name": "workflow_dispatch", "ref": MAIN_REF},
            "inputs": {"publish_release": True, "portable": True, "plugin_set": "priority"},
            "needs": {
                "build-and-stage": {"result": "success"},
                "build-and-stage-windows": {"result": "success"},
            },
        }
        self.assertTrue(_eval_job_if(pub_job, base_ctx))

        negatives = [
            ("ref_feature", {"github": {"event_name": "workflow_dispatch", "ref": "refs/heads/feature"}}),
            ("ref_main_suffix", {"github": {"event_name": "workflow_dispatch", "ref": "refs/heads/main-test"}}),
            ("ref_tag", {"github": {"event_name": "workflow_dispatch", "ref": "refs/tags/v1.0.0"}}),
            ("ref_pull", {"github": {"event_name": "workflow_dispatch", "ref": "refs/pull/1/merge"}}),
            ("ref_empty", {"github": {"event_name": "workflow_dispatch", "ref": ""}}),
            ("event_push", {"github": {"event_name": "push", "ref": MAIN_REF}}),
            ("publish_false", {"inputs": {"publish_release": False, "portable": True, "plugin_set": "priority"}}),
            ("portable_false", {"inputs": {"publish_release": True, "portable": False, "plugin_set": "priority"}}),
            ("plugin_full", {"inputs": {"publish_release": True, "portable": True, "plugin_set": "full"}}),
            (
                "linux_failed",
                {"needs": {"build-and-stage": {"result": "failure"}, "build-and-stage-windows": {"result": "success"}}},
            ),
            (
                "linux_skipped",
                {"needs": {"build-and-stage": {"result": "skipped"}, "build-and-stage-windows": {"result": "success"}}},
            ),
            (
                "windows_failed",
                {"needs": {"build-and-stage": {"result": "success"}, "build-and-stage-windows": {"result": "failure"}}},
            ),
            (
                "windows_skipped",
                {"needs": {"build-and-stage": {"result": "success"}, "build-and-stage-windows": {"result": "skipped"}}},
            ),
        ]
        for label, override in negatives:
            with self.subTest(case=label):
                ctx = dict(base_ctx)
                ctx.update(override)
                self.assertFalse(_eval_job_if(pub_job, ctx), f"unexpectedly allowed {label}")

    def test_verify_checked_out_source_commit_step(self) -> None:
        script = _find_step(self.wf, "build-and-stage", "Verify checked-out source commit")["run"]
        cases = [
            ("match", VALID_SHA, VALID_SHA, 0, True),
            ("mismatch", VALID_SHA, OTHER_SHA, 0, False),
            ("git_error", VALID_SHA, "", 1, False),
            ("short_head", VALID_SHA, VALID_SHA[:12], 0, False),
            ("bad_github_sha", "not-a-sha", VALID_SHA, 0, False),
            ("empty_github_sha", "", VALID_SHA, 0, False),
            ("uppercase_github_sha", VALID_SHA.upper(), VALID_SHA.upper(), 0, False),
        ]
        for label, gh_sha, head_sha, git_rc, expect_ok in cases:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory(prefix="relwf-sha-") as td:
                    fake_bin = Path(td) / "bin"
                    fake_bin.mkdir()
                    _write_exec(
                        fake_bin / "git",
                        f"#!{sys.executable}\n"
                        "import sys\n"
                        "if sys.argv[1:] != ['rev-parse', '--verify', 'HEAD']:\n"
                        "    sys.exit(99)\n"
                        f"sys.stdout.write({(head_sha + chr(10))!r})\n"
                        f"sys.exit({git_rc})\n",
                    )
                    proc = subprocess.run(
                        ["bash", "-c", script],
                        env={"PATH": f"{fake_bin}:/usr/bin:/bin", "GITHUB_SHA": gh_sha},
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if expect_ok:
                        self.assertEqual(proc.returncode, 0, proc.stderr)
                    else:
                        self.assertNotEqual(proc.returncode, 0, f"unexpected pass for {label}")

    def _run_linux_meta(
        self,
        *,
        version: str,
        publish: str = "false",
        portable: str = "true",
        plugin_set: str = "priority",
        target_arch: str = "linux-x86_64",
        uname_m: str = "x86_64",
        github_ref: str = MAIN_REF,
        github_sha: str = VALID_SHA,
    ) -> tuple[subprocess.CompletedProcess[str], dict[str, str]]:
        with tempfile.TemporaryDirectory(prefix="relwf-meta-") as td:
            tmp = Path(td)
            fake_bin = tmp / "bin"
            fake_bin.mkdir()
            _write_exec(fake_bin / "uname", f"#!/bin/sh\nprintf '%s\\n' '{uname_m}'\n")
            gh_out = tmp / "gh_output"
            gh_out.write_text("", encoding="utf-8")
            env = {
                "PATH": f"{fake_bin}:/usr/bin:/bin",
                "GITHUB_OUTPUT": str(gh_out),
                "INPUT_VERSION": version,
                "PUBLISH_RELEASE": publish,
                "INPUT_PORTABLE": portable,
                "INPUT_PLUGIN_SET": plugin_set,
                "TARGET_ARCH": target_arch,
                "BLOOD_CPU": "generic",
                "GITHUB_REF": github_ref,
                "GITHUB_SHA": github_sha,
            }
            proc = subprocess.run(
                ["bash", "-c", self.meta_script],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            return proc, _parse_kv(gh_out)

    def test_semver_prerelease_build_metadata_and_gates_linux_meta(self) -> None:
        valid_cases = [
            ("v1.0.0", "false", "1.0.0", "priority", "14", "linux-x86_64", "x86_64"),
            ("v1.0.0-alpha.10", "true", "1.0.0-alpha.10", "priority", "14", "linux-x86_64", "x86_64"),
            ("v0.1.0", "false", "0.1.0", "full", "27", "linux-arm64", "aarch64"),
            ("v1.0.0+build-1", "false", "1.0.0", "priority", "14", "linux-x86_64", "x86_64"),
            ("v1.2.3-rc.1", "true", "1.2.3-rc.1", "priority", "14", "linux-arm64", "aarch64"),
            ("v1.2.3-rc.1+build.1", "true", "1.2.3-rc.1", "priority", "14", "linux-x86_64", "x86_64"),
            ("v1.0.0-0a.rc-1+001.meta-2", "true", "1.0.0-0a.rc-1", "priority", "14", "linux-x86_64", "x86_64"),
        ]
        for ver, want_pre, want_cli, pset, want_cnt, arch, mach in valid_cases:
            with self.subTest(valid=ver, plugin_set=pset, arch=arch):
                proc, out = self._run_linux_meta(
                    version=ver,
                    publish="false",
                    portable="true",
                    plugin_set=pset,
                    target_arch=arch,
                    uname_m=mach,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(out["version"], ver)
                self.assertEqual(out["prerelease"], want_pre)
                self.assertEqual(out["expected_cli_version"], want_cli)
                self.assertEqual(out["expected_plugin_count"], want_cnt)
                self.assertEqual(out["artifact_name"], f"beichenmc-{ver}-{arch}")

        # Positive publish control: main ref + 40-hex SHA + priority + portable=true + semver+build.
        proc, out = self._run_linux_meta(
            version="v2.0.0-beta.1+sha.01ab",
            publish="true",
            portable="true",
            plugin_set="priority",
            github_ref=MAIN_REF,
            github_sha=VALID_SHA,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(out["prerelease"], "true")

        # Positive artifact-only control: non-main ref with plugin_set=full remains allowed when publish=false.
        proc, out = self._run_linux_meta(
            version="v2.0.0-beta.1",
            publish="false",
            portable="true",
            plugin_set="full",
            github_ref="refs/heads/feature",
            github_sha=VALID_SHA,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(out["expected_plugin_count"], "27")

        invalid_versions = [
            "",
            "native",
            "alpha.1",
            "1.0.0",
            "v1.0",
            "v01.0.0",
            "v1.0.01",
            "v1.0.0-01",
            "v1.0.0-",
            "v1.0.0-alpha..1",
            "v1.0.0+",
            "v1.0.0+build..1",
            "v1.0.0..1",
            "v1.0.0-alpha.1+",
            "v1.0.0 bad",
        ]
        for bad in invalid_versions:
            with self.subTest(invalid_version=bad):
                proc, _ = self._run_linux_meta(version=bad)
                self.assertNotEqual(proc.returncode, 0, f"unexpectedly accepted {bad!r}")

        # Policy gate negatives.
        for label, kwargs in (
            ("publish_full_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "plugin_set": "full"}),
            ("publish_no_portable_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "portable": "false"}),
            ("publish_empty_portable_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "portable": ""}),
            ("publish_empty_plugin_set_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "plugin_set": ""}),
            ("publish_feature_ref_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_ref": "refs/heads/feature"}),
            ("publish_main_backup_ref_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_ref": "refs/heads/main-backup"}),
            ("publish_case_ref_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_ref": "refs/heads/Main"}),
            ("publish_tag_ref_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_ref": "refs/tags/v1.0.0-rc.1"}),
            ("publish_empty_ref_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_ref": ""}),
            ("publish_empty_sha_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_sha": ""}),
            ("publish_short_sha_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_sha": VALID_SHA[:16]}),
            ("publish_upper_sha_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_sha": VALID_SHA.upper()}),
            ("publish_nonhex_sha_rejected", {"version": "v1.0.0-rc.1", "publish": "true", "github_sha": "g" + "0" * 39}),
            ("bad_plugin_set_rejected", {"version": "v1.0.0-rc.1", "plugin_set": "all"}),
            ("arch_mismatch_rejected", {"version": "v1.0.0-rc.1", "target_arch": "linux-arm64", "uname_m": "x86_64"}),
        ):
            with self.subTest(gate=label):
                proc, _ = self._run_linux_meta(**kwargs)
                self.assertNotEqual(proc.returncode, 0, f"unexpectedly accepted {label}")

    def test_publish_meta_prerelease_and_guards(self) -> None:
        cases = [
            ("v1.0.0", "true", "true", "priority", MAIN_REF, VALID_SHA, 0, "false"),
            ("v1.0.0+build-1", "true", "true", "priority", MAIN_REF, VALID_SHA, 0, "false"),
            ("v1.0.0-rc.1+build.1", "true", "true", "priority", MAIN_REF, VALID_SHA, 0, "true"),
            ("v1.0.0-rc.1", "false", "true", "priority", MAIN_REF, VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "full", MAIN_REF, VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "", MAIN_REF, VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "false", "priority", MAIN_REF, VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "", "priority", MAIN_REF, VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", "refs/heads/feature", VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", "refs/heads/main-backup", VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", "refs/heads/Main", VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", "refs/tags/v1.0.0-rc.1", VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", "", VALID_SHA, 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", MAIN_REF, "", 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", MAIN_REF, VALID_SHA[:12], 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", MAIN_REF, VALID_SHA.upper(), 1, None),
            ("v1.0.0-rc.1", "true", "true", "priority", MAIN_REF, "z" + "0" * 39, 1, None),
            ("v1.0.0-01", "true", "true", "priority", MAIN_REF, VALID_SHA, 1, None),
            ("native", "true", "true", "priority", MAIN_REF, VALID_SHA, 1, None),
        ]
        for ver, pub, port, pset, ref, sha, want_rc, want_pre in cases:
            with self.subTest(version=ver, publish=pub, portable=port, plugin_set=pset, ref=ref, sha=sha[:8]):
                with tempfile.TemporaryDirectory(prefix="relwf-pubmeta-") as td:
                    gh_out = Path(td) / "gh_output"
                    gh_out.write_text("", encoding="utf-8")
                    env = {
                        "PATH": "/usr/bin:/bin",
                        "GITHUB_OUTPUT": str(gh_out),
                        "INPUT_VERSION": ver,
                        "PUBLISH_RELEASE": pub,
                        "INPUT_PORTABLE": port,
                        "INPUT_PLUGIN_SET": pset,
                        "GITHUB_REF": ref,
                        "GITHUB_SHA": sha,
                    }
                    proc = subprocess.run(
                        ["bash", "-c", self.pub_meta_script],
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if want_rc == 0:
                        self.assertEqual(proc.returncode, 0, proc.stderr)
                        out = _parse_kv(gh_out)
                        self.assertEqual(out["prerelease"], want_pre)
                    else:
                        self.assertNotEqual(proc.returncode, 0)

    def test_overwrite_guard_http_status_matrix_and_url_encoding(self) -> None:
        scenarios = [
            ("404_http2_allowed", "v1.0.0-rc.1+build.1", "HTTP/2 404\r\ncontent-type: application/json\r\n\r\n{}\n", 1, "[[]]", 0, MAIN_REF, VALID_SHA, True),
            ("404_http11_allowed", "v1.0.0", "HTTP/1.1 404 Not Found\r\n\r\n{}\n", 1, "[[]]", 0, MAIN_REF, VALID_SHA, True),
            ("redirect_then_404_allowed", "v1.0.0", "HTTP/1.1 302 Found\r\n\r\nHTTP/2 404\r\n\r\n{}\n", 1, "[[]]", 0, MAIN_REF, VALID_SHA, True),
            ("404_other_draft_allowed", "v1.0.0-rc.1+build.1", "HTTP/2 404\r\n\r\n{}\n", 1, json.dumps([[{"tag_name": "v1.0.0-rc.1", "draft": True}]]), 0, MAIN_REF, VALID_SHA, True),
            ("404_matching_draft_page2_refused", "v1.0.0-rc.1+build.1", "HTTP/2 404\r\n\r\n{}\n", 1, json.dumps([[{"tag_name": "v0.9.0", "draft": False}], [{"tag_name": "v1.0.0-rc.1+build.1", "draft": True}]]), 0, MAIN_REF, VALID_SHA, False),
            ("404_matching_published_in_list_refused", "v1.0.0", "HTTP/2 404\r\n\r\n{}\n", 1, json.dumps([[{"tag_name": "v1.0.0", "draft": False}]]), 0, MAIN_REF, VALID_SHA, False),
            ("404_releases_list_error_refused", "v1.0.0", "HTTP/2 404\r\n\r\n{}\n", 1, "", 1, MAIN_REF, VALID_SHA, False),
            ("404_releases_list_bad_json_refused", "v1.0.0", "HTTP/2 404\r\n\r\n{}\n", 1, "{not json", 0, MAIN_REF, VALID_SHA, False),
            ("404_releases_list_wrong_shape_refused", "v1.0.0", "HTTP/2 404\r\n\r\n{}\n", 1, json.dumps({"message": "unexpected"}), 0, MAIN_REF, VALID_SHA, False),
            ("200_existing_refused", "v1.0.0-rc.1+build.1", "HTTP/2 200\r\n\r\n{\"id\":1}\n", 0, "[[]]", 0, MAIN_REF, VALID_SHA, False),
            ("403_denied_refused", "v1.0.0", "HTTP/2 403\r\n\r\n{}\n", 1, "[[]]", 0, MAIN_REF, VALID_SHA, False),
            ("500_error_refused", "v1.0.0", "HTTP/2 500\r\n\r\n{}\n", 1, "[[]]", 0, MAIN_REF, VALID_SHA, False),
            ("empty_output_refused", "v1.0.0", "", 1, "[[]]", 0, MAIN_REF, VALID_SHA, False),
            ("malformed_header_refused", "v1.0.0", "not http at all\n", 1, "[[]]", 0, MAIN_REF, VALID_SHA, False),
            ("non_main_ref_refused", "v1.0.0", "HTTP/2 404\r\n\r\n{}\n", 1, "[[]]", 0, "refs/heads/feature", VALID_SHA, False),
            ("bad_sha_refused", "v1.0.0", "HTTP/2 404\r\n\r\n{}\n", 1, "[[]]", 0, MAIN_REF, "short", False),
        ]
        repo = "example-org/example-repo"
        for label, version, stdout_text, gh_rc, list_stdout, list_rc, ref, sha, expect_ok in scenarios:
            with self.subTest(scenario=label):
                with tempfile.TemporaryDirectory(prefix="relwf-ow-") as td:
                    tmp = Path(td)
                    fake_bin = tmp / "bin"
                    fake_bin.mkdir()
                    cfg_path = tmp / "gh_cfg.json"
                    calls_log = tmp / "gh_calls.jsonl"
                    encoded = version.replace("+", "%2B")
                    cfg_path.write_text(
                        json.dumps({
                            "include": {
                                f"repos/{repo}/releases/tags/{encoded}": {"stdout": stdout_text, "rc": gh_rc}
                            },
                            "paginate": {
                                f"repos/{repo}/releases?per_page=100": {"stdout": list_stdout, "rc": list_rc}
                            },
                        }),
                        encoding="utf-8",
                    )
                    _write_gh_stub(fake_bin, cfg_path, calls_log)
                    env = {
                        "PATH": f"{fake_bin}:/usr/bin:/bin",
                        "GH_TOKEN": "stub-token-not-real",
                        "VERSION": version,
                        "GITHUB_REPOSITORY": repo,
                        "GITHUB_REF": ref,
                        "GITHUB_SHA": sha,
                    }
                    proc = subprocess.run(
                        ["bash", "-c", self.overwrite_script],
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if expect_ok:
                        self.assertEqual(proc.returncode, 0, proc.stderr)
                    else:
                        self.assertNotEqual(proc.returncode, 0, f"expected refusal for {label}")
                    calls = _read_calls(calls_log)
                    if ref == MAIN_REF and sha == VALID_SHA:
                        self.assertTrue(calls, f"expected gh api call for {label}")
                        if "+" in version:
                            self.assertIn("%2B", " ".join(calls[0]))
                        if expect_ok:
                            self.assertEqual(len(calls), 2, f"expected tag lookup + paginated draft scan, got {calls!r}")
                            self.assertIn("--paginate", calls[1])
                            self.assertIn("--slurp", calls[1])
                            self.assertEqual(calls[1][-1], f"repos/{repo}/releases?per_page=100")
                    else:
                        self.assertEqual(calls, [], f"expected fail-fast before gh api for {label}")

        # Missing GITHUB_REPOSITORY or missing gh binary must fail closed.
        with tempfile.TemporaryDirectory(prefix="relwf-norepo-") as td:
            fake_bin = Path(td) / "bin"
            fake_bin.mkdir()
            _write_exec(fake_bin / "gh", "#!/bin/sh\nexit 1\n")
            proc = subprocess.run(
                ["bash", "-c", self.overwrite_script],
                env={
                    "PATH": f"{fake_bin}:/usr/bin:/bin",
                    "VERSION": "v1.0.0",
                    "GITHUB_REPOSITORY": "",
                    "GITHUB_REF": MAIN_REF,
                    "GITHUB_SHA": VALID_SHA,
                },
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
        with tempfile.TemporaryDirectory(prefix="relwf-nogh-") as td:
            empty_bin = Path(td) / "empty"
            empty_bin.mkdir()
            proc = subprocess.run(
                ["bash", "-c", self.overwrite_script],
                env={
                    "PATH": f"{empty_bin}:/usr/bin:/bin",
                    "VERSION": "v1.0.0",
                    "GITHUB_REPOSITORY": repo,
                    "GITHUB_REF": MAIN_REF,
                    "GITHUB_SHA": VALID_SHA,
                },
                capture_output=True,
                text=True,
                check=False,
            )
            # Only expect pass if host unexpectedly ships gh in /usr/bin; fail closed when absent.
            if not (Path("/usr/bin/gh").exists() or Path("/bin/gh").exists()):
                self.assertNotEqual(proc.returncode, 0)

    def test_create_release_step_url_encoding_conflict_and_create_only(self) -> None:
        repo = "example-org/example-repo"

        def run_create(
            *,
            version: str,
            prerelease: str = "true",
            github_ref: str = MAIN_REF,
            github_sha: str = VALID_SHA,
            github_repo: str = repo,
            matching_refs: str = "",
            matching_rc: int = 0,
            commit_sha: str = VALID_SHA,
            commit_rc: int = 0,
            create_rc: int = 0,
        ) -> tuple[subprocess.CompletedProcess[str], list[list[str]]]:
            with tempfile.TemporaryDirectory(prefix="relwf-create-") as td:
                tmp = Path(td)
                pub = tmp / "dist" / "publish"
                pub.mkdir(parents=True)
                for fname in (
                    f"beichenmc-{version}-linux-x86_64.tar.gz",
                    f"beichenmc-{version}-linux-arm64.tar.gz",
                    f"beichenmc-{version}-windows-x86_64.zip",
                    "SHA256SUMS",
                    "stray.tar.gz",
                ):
                    (pub / fname).write_bytes(b"stub")
                fake_bin = tmp / "bin"
                fake_bin.mkdir()
                cfg_path = tmp / "gh_cfg.json"
                calls_log = tmp / "gh_calls.jsonl"
                encoded = version.replace("+", "%2B")
                cfg_path.write_text(
                    json.dumps({
                        "jq": {
                            f"repos/{repo}/git/matching-refs/tags/{encoded}|.[].ref": {
                                "stdout": matching_refs,
                                "rc": matching_rc,
                            },
                            f"repos/{repo}/commits/{encoded}|.sha": {
                                "stdout": commit_sha + ("\n" if commit_sha else ""),
                                "rc": commit_rc,
                            },
                        },
                        "release_create": {"rc": create_rc},
                    }),
                    encoding="utf-8",
                )
                _write_gh_stub(fake_bin, cfg_path, calls_log)
                env = {
                    "PATH": f"{fake_bin}:/usr/bin:/bin",
                    "GH_TOKEN": "stub-token-not-real",
                    "VERSION": version,
                    "PRERELEASE": prerelease,
                    "GITHUB_REPOSITORY": github_repo,
                    "GITHUB_REF": github_ref,
                    "GITHUB_SHA": github_sha,
                }
                proc = subprocess.run(
                    ["bash", "-c", self.create_script],
                    cwd=str(tmp),
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                return proc, _read_calls(calls_log)

        # Positive 1: +build prerelease with prefix-only tag (no exact match).
        v_pre = "v1.0.0-rc.1+build.1"
        proc, calls = run_create(version=v_pre, prerelease="true", matching_refs=f"refs/tags/{v_pre}0\n")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(calls), 2, calls)
        self.assertEqual(calls[0], ["api", f"repos/{repo}/git/matching-refs/tags/v1.0.0-rc.1%2Bbuild.1", "--jq", ".[].ref"])
        create_argv = calls[1]
        self.assertEqual(create_argv[:3], ["release", "create", v_pre])
        self.assertIn("--latest=false", create_argv)
        self.assertIn("--prerelease", create_argv)
        self.assertEqual(create_argv[create_argv.index("--repo") + 1], repo)
        self.assertEqual(create_argv[create_argv.index("--target") + 1], VALID_SHA)
        self.assertNotIn("dist/publish/stray.tar.gz", create_argv)
        for expected_asset in (
            f"dist/publish/beichenmc-{v_pre}-linux-x86_64.tar.gz",
            f"dist/publish/beichenmc-{v_pre}-linux-arm64.tar.gz",
            f"dist/publish/beichenmc-{v_pre}-windows-x86_64.zip",
            "dist/publish/SHA256SUMS",
        ):
            self.assertIn(expected_asset, create_argv)

        # Positive 2: +build stable release where exact tag already resolves to VALID_SHA.
        v_stable = "v1.0.0+build.2"
        proc, calls = run_create(
            version=v_stable,
            prerelease="false",
            matching_refs=f"refs/tags/{v_stable}\n",
            commit_sha=VALID_SHA,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(calls), 3, calls)
        self.assertEqual(calls[0], ["api", f"repos/{repo}/git/matching-refs/tags/v1.0.0%2Bbuild.2", "--jq", ".[].ref"])
        self.assertEqual(calls[1], ["api", f"repos/{repo}/commits/v1.0.0%2Bbuild.2", "--jq", ".sha"])
        self.assertEqual(calls[2][:3], ["release", "create", v_stable])
        self.assertIn("--latest=false", calls[2])
        self.assertNotIn("--prerelease", calls[2])

        # Negative controls: must fail closed and never invoke release edit/clobber (nor create except concurrent test).
        negatives = [
            ("conflicting_tag_sha", {"version": v_pre, "matching_refs": f"refs/tags/{v_pre}\n", "commit_sha": OTHER_SHA}),
            ("empty_commit_sha", {"version": v_pre, "matching_refs": f"refs/tags/{v_pre}\n", "commit_sha": ""}),
            ("malformed_commit_sha", {"version": v_pre, "matching_refs": f"refs/tags/{v_pre}\n", "commit_sha": "not-hex"}),
            ("matching_refs_api_error", {"version": v_pre, "matching_rc": 1}),
            ("commits_api_error", {"version": v_pre, "matching_refs": f"refs/tags/{v_pre}\n", "commit_rc": 1}),
            ("non_main_ref", {"version": v_pre, "github_ref": "refs/heads/feature"}),
            ("case_mismatch_ref", {"version": v_pre, "github_ref": "refs/heads/Main"}),
            ("empty_sha", {"version": v_pre, "github_sha": ""}),
            ("short_sha", {"version": v_pre, "github_sha": VALID_SHA[:16]}),
            ("upper_sha", {"version": v_pre, "github_sha": VALID_SHA.upper()}),
            ("missing_repo", {"version": v_pre, "github_repo": ""}),
            ("bad_prerelease", {"version": v_pre, "prerelease": "maybe"}),
            ("empty_prerelease", {"version": v_pre, "prerelease": ""}),
            ("concurrent_create_failure", {"version": v_pre, "create_rc": 1}),
        ]
        for label, kwargs in negatives:
            with self.subTest(negative=label):
                proc, calls = run_create(**kwargs)
                self.assertNotEqual(proc.returncode, 0, f"unexpected pass for {label}")
                for argv in calls:
                    self.assertNotEqual(argv[:2], ["release", "edit"])
                    self.assertNotIn("--clobber", argv)
                if label != "concurrent_create_failure":
                    self.assertFalse(any(a[:2] == ["release", "create"] for a in calls), f"release create called for {label}")

    def test_publish_verify_all_three_artifacts_and_combined_sums(self) -> None:
        pub_verify = _find_step(
            self.wf,
            "publish-release",
            "Verify all 3 platform artifacts and build combined SHA256SUMS",
        )["run"]
        version = "v1.0.0-rc.1+build.1"
        specs = [
            ("linux-x86_64", f"beichenmc-{version}-linux-x86_64.tar.gz", b"x64"),
            ("linux-arm64", f"beichenmc-{version}-linux-arm64.tar.gz", b"arm64"),
            ("windows-x86_64", f"beichenmc-{version}-windows-x86_64.zip", b"win"),
        ]

        def run_with_mutation(mode: str) -> tuple[subprocess.CompletedProcess[str], Path]:
            td = tempfile.TemporaryDirectory(prefix="relwf-pub3-")
            self.addCleanup(td.cleanup)
            root = Path(td.name)
            for plat, fname, payload in specs:
                d = root / "dist" / "staged" / plat
                d.mkdir(parents=True)
                if mode == "missing_arm64" and plat == "linux-arm64":
                    continue
                (d / fname).write_bytes(payload)
                digest = hashlib.sha256(payload).hexdigest()
                if mode == "extra_line" and plat == "linux-x86_64":
                    (d / "SHA256SUMS").write_text(f"{digest}  {fname}\n{digest}  {fname}\n", encoding="utf-8")
                elif mode == "wrong_name" and plat == "windows-x86_64":
                    (d / "SHA256SUMS").write_text(f"{digest}  other.zip\n", encoding="utf-8")
                elif mode == "bad_hash" and plat == "linux-arm64":
                    (d / "SHA256SUMS").write_text(f"{'0' * 64}  {fname}\n", encoding="utf-8")
                else:
                    (d / "SHA256SUMS").write_text(f"{digest}  {fname}\n", encoding="utf-8")
            proc = subprocess.run(
                ["bash", "-c", pub_verify],
                cwd=str(root),
                env={"PATH": "/usr/bin:/bin", "VERSION": version},
                capture_output=True,
                text=True,
                check=False,
            )
            return proc, root

        proc_ok, root_ok = run_with_mutation("ok")
        self.assertEqual(proc_ok.returncode, 0, proc_ok.stderr)
        combined = (root_ok / "dist" / "publish" / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(combined), 3)
        self.assertEqual(
            [line.split("  ", 1)[1] for line in combined],
            sorted(fname for _, fname, _ in specs),
        )
        for bad in ("missing_arm64", "extra_line", "wrong_name", "bad_hash"):
            with self.subTest(mutation=bad):
                proc_bad, _ = run_with_mutation(bad)
                self.assertNotEqual(proc_bad.returncode, 0, f"unexpected pass for {bad}")

    def test_no_relr_cc_wrapper_behavior(self) -> None:
        self.assertTrue(
            PROVIDER_SCRIPT_PATH.is_file() and not PROVIDER_SCRIPT_PATH.is_symlink(),
            f"missing real provider script {PROVIDER_SCRIPT_PATH}; refusing to test a shim",
        )
        script_text = PROVIDER_SCRIPT_PATH.read_text(encoding="utf-8")
        helper_src = (
            _extract_bash_function(script_text, "escape_sq")
            + "\n"
            + _extract_bash_function(script_text, "write_cc_wrapper")
        )
        probe_cases = (
            [],
            ["-c", "a.c", "-o", "a.o"],
            ["-S", "a.c"],
            ["-E", "a.c"],
            ["-fsyntax-only", "a.c"],
            ["-M", "a.c"],
            ["-MM", "a.c"],
            ["--version"],
            ["-dumpversion"],
            ["-dumpfullversion"],
            ["-dumpmachine"],
            ["-dumpbase", "a"],
            ["-print-search-dirs"],
            ["--print-resource-dir"],
            ["-v"],
            ["-###"],
            ["-help"],
            ["--help"],
        )
        link_cases = (
            ["a.o", "-o", "app"],
            ["-shared", "p.o", "-o", "p.so"],
            ["-L/other/lib", "a.o", "-o", "app"],
        )
        with tempfile.TemporaryDirectory(prefix="relwf-cc-") as td:
            tmp = Path(td)
            fake_bin = tmp / "bin"
            fake_bin.mkdir()
            log_file = tmp / "cc_args.jsonl"
            fake_cc_stub = (
                f"#!{sys.executable}\n"
                "import json, sys\n"
                f"with open({str(log_file)!r}, 'a', encoding='utf-8') as fh:\n"
                "    fh.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            )
            _write_exec(fake_bin / "clang", fake_cc_stub)
            alt_cc = fake_bin / "alt-clang"
            _write_exec(alt_cc, fake_cc_stub)

            for label, dir_name, base_cc_env in (
                ("default_clang", "provider-out", None),
                ("space_and_quote_alt_cc", "provider out'1", str(alt_cc)),
            ):
                with self.subTest(case=label):
                    out_dir = tmp / dir_name
                    out_dir.mkdir()
                    log_file.write_text("", encoding="utf-8")
                    gen = subprocess.run(
                        ["bash", "-euo", "pipefail", "-c", helper_src + '\nwrite_cc_wrapper "$1"\n', "_", str(out_dir)],
                        env={"PATH": "/usr/bin:/bin"},
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(gen.returncode, 0, gen.stderr)
                    cc_path = out_dir / "cc"
                    self.assertTrue(cc_path.is_file())
                    self.assertFalse(cc_path.is_symlink())
                    self.assertNotEqual(cc_path.stat().st_mode & stat.S_IXUSR, 0)
                    syntax = subprocess.run(["bash", "-n", str(cc_path)], capture_output=True, text=True, check=False)
                    self.assertEqual(syntax.returncode, 0, syntax.stderr)

                    run_env = {"PATH": f"{fake_bin}:/usr/bin:/bin"}
                    if base_cc_env is not None:
                        run_env["BEICHEN_BASE_CC"] = base_cc_env

                    for args in (*probe_cases, *link_cases):
                        res = subprocess.run([str(cc_path), *args], env=run_env, capture_output=True, text=True, check=False)
                        self.assertEqual(res.returncode, 0, f"{args!r}: {res.stderr}")

                    recorded = [json.loads(line) for line in log_file.read_text(encoding="utf-8").splitlines() if line]
                    self.assertEqual(len(recorded), len(probe_cases) + len(link_cases))
                    expected_lib_flag = f"-L{out_dir / 'lib'}"
                    for args, got in zip(probe_cases, recorded[: len(probe_cases)]):
                        self.assertEqual(got, args, f"probe/compile args altered: {args!r} -> {got!r}")
                    for args, got in zip(link_cases, recorded[len(probe_cases) :]):
                        self.assertEqual(got[0], expected_lib_flag, got)
                        self.assertEqual(got[1:-1], args, got)
                        self.assertEqual(got[-1], "-Wl,-z,nopack-relative-relocs", got)
                        self.assertFalse(any("rpath" in item.lower() for item in got), got)

    def test_portable_provider_step_cli_env_and_fail_closed(self) -> None:
        step_cases = (
            ("release_x64", self.provider_step_script, "linux-x86_64", "4"),
            ("release_arm64", self.provider_step_script, "linux-arm64", "4"),
            ("ci_x64", self.ci_provider_step_script, "linux-x86_64", "4"),
            ("ci_arm64", self.ci_provider_step_script, "linux-arm64", "4"),
            ("arm64_accept", self.arm64_provider_step_script, "linux-arm64", "3"),
        )
        mutations = (
            "ok",
            "exit_fail",
            "missing_cc",
            "symlink_cc",
            "nonexec_cc",
            "missing_ssl",
            "empty_ssl",
            "symlink_ssl",
            "missing_crypto",
            "empty_crypto",
            "symlink_crypto",
        )
        for label, script, arch, jobs in step_cases:
            for mode in mutations:
                if label != "release_x64" and mode != "ok":
                    continue
                with self.subTest(step=label, mode=mode):
                    with tempfile.TemporaryDirectory(prefix="relwf-prov-") as td:
                        tmp = Path(td)
                        repo = tmp / "repo"
                        (repo / "tools").mkdir(parents=True)
                        runner_temp = tmp / "rtmp"
                        runner_temp.mkdir()
                        pkg_cache = tmp / "pkgs"
                        pkg_cache.mkdir()
                        gh_env = tmp / "gh_env"
                        gh_env.write_text("", encoding="utf-8")
                        args_log = tmp / "prov_args.json"
                        stub = (
                            f"#!{sys.executable}\n"
                            "import json, os, pathlib, sys\n"
                            "args = sys.argv[1:]\n"
                            f"pathlib.Path({str(args_log)!r}).write_text(json.dumps(args), encoding='utf-8')\n"
                            f"mode = {mode!r}\n"
                            "if mode == 'exit_fail':\n"
                            "    sys.exit(1)\n"
                            "out = pathlib.Path(args[args.index('--out') + 1])\n"
                            "lib = out / 'lib'\n"
                            "lib.mkdir(exist_ok=True)\n"
                            "real_dir = out.parent / 'real'\n"
                            "real_dir.mkdir(exist_ok=True)\n"
                            "if mode == 'symlink_cc':\n"
                            "    t = real_dir / 'cc'\n"
                            "    t.write_text('#!/bin/sh\\n', encoding='utf-8')\n"
                            "    os.chmod(t, 0o755)\n"
                            "    (out / 'cc').symlink_to(t)\n"
                            "elif mode != 'missing_cc':\n"
                            "    (out / 'cc').write_text('#!/bin/sh\\n', encoding='utf-8')\n"
                            "    os.chmod(out / 'cc', 0o644 if mode == 'nonexec_cc' else 0o755)\n"
                            "for name, miss, empty, sym in (\n"
                            "    ('libanomaly_awslc_ssl.a', 'missing_ssl', 'empty_ssl', 'symlink_ssl'),\n"
                            "    ('libanomaly_awslc_crypto.a', 'missing_crypto', 'empty_crypto', 'symlink_crypto'),\n"
                            "):\n"
                            "    dst = lib / name\n"
                            "    if mode == sym:\n"
                            "        t = real_dir / name\n"
                            "        t.write_bytes(b'a')\n"
                            "        dst.symlink_to(t)\n"
                            "    elif mode == empty:\n"
                            "        dst.write_bytes(b'')\n"
                            "    elif mode != miss:\n"
                            "        dst.write_bytes(b'archive')\n"
                        )
                        _write_exec(repo / "tools" / "build_linux_awslc.sh", stub)
                        proc = subprocess.run(
                            ["bash", "-c", script],
                            cwd=str(repo),
                            env={
                                "PATH": "/usr/bin:/bin",
                                "RUNNER_TEMP": str(runner_temp),
                                "GITHUB_ENV": str(gh_env),
                                "TARGET_ARCH": arch,
                                "BLOOD_PKG_CACHE": str(pkg_cache),
                                "BLOOD_JOBS": jobs,
                            },
                            capture_output=True,
                            text=True,
                            check=False,
                        )
                        if mode == "ok":
                            self.assertEqual(proc.returncode, 0, proc.stderr)
                            argv = json.loads(args_log.read_text(encoding="utf-8"))
                            self.assertEqual(len(argv), 8, argv)
                            out_path = Path(argv[argv.index("--out") + 1])
                            self.assertEqual(
                                argv,
                                ["--arch", arch, "--pkg-cache", str(pkg_cache), "--out", str(out_path), "--jobs", jobs],
                            )
                            self.assertEqual(out_path.parent, runner_temp)
                            self.assertEqual(stat.S_IMODE(out_path.stat().st_mode), 0o700)
                            kv = _parse_kv(gh_env)
                            self.assertEqual(kv["BLOOD_CC"], str(out_path / "cc"))
                            self.assertEqual(kv["BLOOD_OBJ_CACHE"], "0")
                        else:
                            self.assertNotEqual(proc.returncode, 0, f"unexpected pass for {mode}")
                            self.assertNotIn("BLOOD_CC=", gh_env.read_text(encoding="utf-8"))

    def test_verify_sha256sums_step_strict_and_exact_name(self) -> None:
        artifact = "beichenmc-v1.0.0-rc.1+build.1-linux-x86_64"
        fname = f"{artifact}.tar.gz"
        with tempfile.TemporaryDirectory(prefix="relwf-sums-") as td:
            dist = Path(td) / "dist" / "release"
            dist.mkdir(parents=True)
            data = b"archive-bytes"
            (dist / fname).write_bytes(data)
            good_hash = hashlib.sha256(data).hexdigest()

            cases = [
                ("valid", f"{good_hash}  {fname}\n", True),
                ("wrong_hash", f"{'0' * 64}  {fname}\n", False),
                ("wrong_name", f"{good_hash}  other.tar.gz\n", False),
                ("extra_line", f"{good_hash}  {fname}\n{good_hash}  {fname}\n", False),
                ("single_space_malformed", f"{good_hash} {fname}\n", False),
                ("uppercase_hash", f"{good_hash.upper()}  {fname}\n", False),
                ("leading_comment_strict", f"# comment\n{good_hash}  {fname}\n", False),
            ]
            for label, content, expect_ok in cases:
                with self.subTest(case=label):
                    (dist / "SHA256SUMS").write_text(content, encoding="utf-8")
                    proc = subprocess.run(
                        ["bash", "-c", self.sums_script],
                        cwd=str(td),
                        env={"PATH": "/usr/bin:/bin", "ARTIFACT_NAME": artifact},
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if expect_ok:
                        self.assertEqual(proc.returncode, 0, proc.stderr)
                    else:
                        self.assertNotEqual(proc.returncode, 0, f"unexpected pass for {label}")

    def test_inline_elf_relr_python_check_positives_and_negatives(self) -> None:
        def run_case(
            *,
            machine: int,
            stub_machine: int,
            ei_class: int = 2,
            dyn_out: str = " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\n",
            sec_out: str = "  [ 1] .rela.dyn RELA 0000000000001000\n",
            ver_out: str = "Version needs section '.gnu.version_r' contains 1 entries:\n  0x0010: Name: GLIBC_2.36 Flags: none Version: 2\n",
        ) -> subprocess.CompletedProcess[str]:
            with tempfile.TemporaryDirectory(prefix="relwf-elf-") as td:
                tmp = Path(td)
                pkg = tmp / "bundle"
                (pkg / "plugins").mkdir(parents=True)
                for rel in ("xbeichen", "xbeichen_proxy", "xb_pregen", "plugins/xb_perms.so"):
                    (pkg / rel).write_bytes(_elf64_stub(stub_machine, ei_class=ei_class))
                fake_bin = tmp / "bin"
                fake_bin.mkdir()
                dyn_f, sec_f, ver_f = tmp / "dyn", tmp / "sec", tmp / "ver"
                dyn_f.write_text(dyn_out, encoding="utf-8")
                sec_f.write_text(sec_out, encoding="utf-8")
                ver_f.write_text(ver_out, encoding="utf-8")
                _write_exec(
                    fake_bin / "readelf",
                    "#!/usr/bin/env bash\n"
                    f"case \"$1\" in -d) cat {dyn_f!s};; -S) cat {sec_f!s};; --version-info) cat {ver_f!s};; *) exit 2;; esac\n",
                )
                return subprocess.run(
                    ["python3", "-B", "-c", self.elf_py, str(pkg), str(machine)],
                    cwd=str(REPO_ROOT),
                    env={"PATH": f"{fake_bin}:/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
                    capture_output=True,
                    text=True,
                    check=False,
                )

        # Positive controls for both architectures (incl. non-OpenSSL runtime libs).
        ok_dyn = (
            " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\n"
            " 0x0000000000000001 (NEEDED) Shared library: [libdl.so.2]\n"
            " 0x0000000000000001 (NEEDED) Shared library: [libpthread.so.0]\n"
        )
        self.assertEqual(run_case(machine=62, stub_machine=62, dyn_out=ok_dyn).returncode, 0)
        self.assertEqual(run_case(machine=183, stub_machine=183, dyn_out=ok_dyn).returncode, 0)

        # Negative controls.
        negatives = [
            ("wrong_machine", {"machine": 62, "stub_machine": 183}),
            ("elf32", {"machine": 62, "stub_machine": 62, "ei_class": 1}),
            ("dt_relr", {"machine": 62, "stub_machine": 62, "dyn_out": " 0x0000000000000024 (RELR) 0x1000\n"}),
            ("dt_relrcount", {"machine": 183, "stub_machine": 183, "dyn_out": " 0x000000006ffffff8 (RELRCOUNT) 2\n"}),
            ("sht_relr", {"machine": 183, "stub_machine": 183, "sec_out": "  [ 2] .relr.dyn RELR 0000000000001000\n"}),
            ("needed_libssl3", {"machine": 62, "stub_machine": 62, "dyn_out": " 0x0000000000000001 (NEEDED) Shared library: [libssl.so.3]\n"}),
            ("needed_libcrypto3", {"machine": 183, "stub_machine": 183, "dyn_out": " 0x0000000000000001 (NEEDED) Shared library: [libcrypto.so.3]\n"}),
            ("needed_libssl11", {"machine": 62, "stub_machine": 62, "dyn_out": " 0x0000000000000001 (NEEDED) Shared library: [libssl.so.1.1]\n"}),
            ("needed_dynamic_awslc", {"machine": 62, "stub_machine": 62, "dyn_out": " 0x0000000000000001 (NEEDED) Shared library: [libanomaly_awslc_crypto.so]\n"}),
            (
                "glibc_abi_dt_relr",
                {
                    "machine": 62,
                    "stub_machine": 62,
                    "ver_out": "Version needs section '.gnu.version_r' contains 1 entries:\n  0x0010: Name: GLIBC_ABI_DT_RELR Flags: none Version: 3\n",
                },
            ),
            (
                "glibc_private",
                {
                    "machine": 183,
                    "stub_machine": 183,
                    "ver_out": "Version needs section '.gnu.version_r' contains 1 entries:\n  0x0010: Name: GLIBC_PRIVATE Flags: none Version: 2\n",
                },
            ),
        ]
        for label, kwargs in negatives:
            with self.subTest(negative=label):
                proc = run_case(**kwargs)
                self.assertNotEqual(proc.returncode, 0, f"unexpected pass for {label}: {proc.stdout}")

    def test_portable_candidate_invocation_both_arches_and_exit_propagation(self) -> None:
        cases = [
            ("linux-x86_64", "linux-x86_64-baseline", "priority", 0, False),
            ("linux-arm64", "linux-arm64", "priority", 0, True),
            ("linux-x86_64", "linux-x86_64-baseline", "full", 10, False),
            ("linux-arm64", "linux-arm64", "priority", 1, True),
        ]
        for arch, ptarget, pset, stub_rc, expect_sysroot in cases:
            with self.subTest(arch=arch, plugin_set=pset, stub_rc=stub_rc):
                with tempfile.TemporaryDirectory(prefix="relwf-port-") as td:
                    tmp = Path(td)
                    repo = tmp / "repo"
                    (repo / "tools").mkdir(parents=True)
                    (repo / "dist" / "release").mkdir(parents=True)
                    fake_bin = tmp / "bin"
                    fake_bin.mkdir()
                    _write_exec(fake_bin / "blood-dev", "#!/bin/sh\necho blood-dev 0.4.0\n")
                    args_log = tmp / "rcc_args.txt"
                    _write_exec(
                        repo / "tools" / "release_check_candidate.sh",
                        "#!/usr/bin/env bash\n"
                        f"printf '%s\\n' \"$@\" > {args_log!s}\n"
                        f"exit {stub_rc}\n",
                    )
                    artifact = f"beichenmc-v1.0.0-rc.1-{arch}"
                    bundle_dir = tmp / artifact
                    bundle_dir.mkdir()
                    (bundle_dir / "README.md").write_text("ok\n", encoding="utf-8")
                    with tarfile.open(repo / "dist" / "release" / f"{artifact}.tar.gz", "w:gz") as tf:
                        tf.add(bundle_dir, arcname=artifact)
                    runner_temp = tmp / "rtmp"
                    runner_temp.mkdir()
                    proc = subprocess.run(
                        ["bash", "-c", self.portable_script],
                        cwd=str(repo),
                        env={
                            "PATH": f"{fake_bin}:/usr/bin:/bin",
                            "RUNNER_TEMP": str(runner_temp),
                            "ARTIFACT_NAME": artifact,
                            "TARGET_ARCH": arch,
                            "PORTABLE_TARGET": ptarget,
                            "PLUGIN_SET": pset,
                            "MAX_GLIBC": "2.38",
                        },
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(proc.returncode, stub_rc, proc.stderr)
                    argv = args_log.read_text(encoding="utf-8").splitlines()
                    self.assertIn("--target", argv)
                    self.assertEqual(argv[argv.index("--target") + 1], ptarget)
                    self.assertEqual(argv[argv.index("--profile") + 1], "awslc")
                    self.assertNotIn("--openssl-prefix", argv)
                    self.assertEqual(argv[argv.index("--max-glibc") + 1], "2.38")
                    self.assertEqual(argv[argv.index("--plugin-set") + 1], pset)
                    if expect_sysroot:
                        self.assertIn("--aarch64-sysroot", argv)
                        self.assertEqual(argv[argv.index("--aarch64-sysroot") + 1], "/")
                    else:
                        self.assertNotIn("--aarch64-sysroot", argv)

    def test_linux_install_blood_step_delegates_pinned_sha256(self) -> None:
        install_script = _find_step(self.wf, "build-and-stage", "Install Blood ")["run"]
        env_base = self.wf["env"]
        # The argument recorder below is executable even if the checkout lost
        # its mode bit. Exercise the real entry point without fetching anything.
        with tempfile.TemporaryDirectory(prefix="relwf-inst-real-") as td:
            proc = subprocess.run(
                [str(REPO_ROOT / "tools" / "install_blood.sh"),
                 "--version", env_base["BLOOD_VERSION"], "--arch", "linux-x86_64",
                 "--sha256", "not-a-digest", "--archive", "missing.tar.gz"],
                cwd=td, env={"PATH": "/usr/bin:/bin", "HOME": td},
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertIn("--sha256", proc.stderr)
            self.assertFalse((Path(td) / ".blood").exists())
        cases = [
            ("linux-x86_64", env_base["BLOOD_LINUX_X64_SHA256"], 0),
            ("linux-arm64", env_base["BLOOD_LINUX_ARM64_SHA256"], 0),
            ("macos-arm64", "", 1),
        ]
        for arch, want_sha, want_rc in cases:
            with self.subTest(arch=arch):
                with tempfile.TemporaryDirectory(prefix="relwf-inst-") as td:
                    tmp = Path(td)
                    (tmp / "tools").mkdir()
                    args_log = tmp / "install_args.txt"
                    _write_exec(
                        tmp / "tools" / "install_blood.sh",
                        f"#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {args_log!s}\n",
                    )
                    run_env = {
                        "PATH": "/usr/bin:/bin",
                        "BLOOD_VERSION": env_base["BLOOD_VERSION"],
                        "BLOOD_LINUX_X64_SHA256": env_base["BLOOD_LINUX_X64_SHA256"],
                        "BLOOD_LINUX_ARM64_SHA256": env_base["BLOOD_LINUX_ARM64_SHA256"],
                        "TARGET_ARCH": arch,
                    }
                    proc = subprocess.run(
                        ["bash", "-c", install_script],
                        cwd=str(tmp),
                        env=run_env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(proc.returncode, want_rc, proc.stderr)
                    if want_rc == 0:
                        self.assertEqual(
                            args_log.read_text(encoding="utf-8").splitlines(),
                            ["--version", "0.0.28", "--arch", arch, "--sha256", want_sha],
                        )
                    else:
                        self.assertFalse(args_log.exists())

    def test_linux_add_blood_to_path_and_verify_step(self) -> None:
        step_script = _find_step(self.wf, "build-and-stage", "Add Blood to PATH and verify")["run"]

        def run_case(
            *,
            ver_output: str = "blood 0.0.28 (#01234567, store vintage #89abcdef)",
            with_bdev: bool = True,
            with_std_store: bool = True,
            symlink_blood: bool = False,
            symlink_std_store: bool = False,
        ) -> tuple[subprocess.CompletedProcess[str], str]:
            with tempfile.TemporaryDirectory(prefix="relwf-bpath-") as td:
                tmp = Path(td)
                home = tmp / "home"
                tc = home / ".blood" / "toolchains" / "v0.0.28"
                tc.mkdir(parents=True)
                gh_path = tmp / "gh_path"
                gh_path.write_text("", encoding="utf-8")
                real_blood = tmp / "real-blood"
                _write_exec(real_blood, f"#!/usr/bin/env bash\nprintf '%s\\n' '{ver_output}'\n")
                if symlink_blood:
                    (tc / "blood").symlink_to(real_blood)
                else:
                    (tc / "blood").write_bytes(real_blood.read_bytes())
                    (tc / "blood").chmod(0o755)
                if with_bdev:
                    _write_exec(tc / "blood-dev", "#!/usr/bin/env bash\necho blood-dev 0.4.0\n")
                if with_std_store:
                    if symlink_std_store:
                        real_store = tmp / "real-store"
                        real_store.mkdir()
                        (tc / "std-store").symlink_to(real_store)
                    else:
                        (tc / "std-store").mkdir()
                proc = subprocess.run(
                    ["bash", "-c", step_script],
                    env={
                        "PATH": "/usr/bin:/bin",
                        "HOME": str(home),
                        "BLOOD_VERSION": "0.0.28",
                        "GITHUB_PATH": str(gh_path),
                    },
                    capture_output=True,
                    text=True,
                    check=False,
                )
                return proc, gh_path.read_text(encoding="utf-8")

        proc_ok, path_out = run_case()
        self.assertEqual(proc_ok.returncode, 0, proc_ok.stderr)
        lines = path_out.splitlines()
        self.assertEqual(len(lines), 2)
        self.assertTrue(lines[0].endswith("/.blood/toolchains/v0.0.28"))
        self.assertTrue(lines[1].endswith("/.blood/bin"))

        for label, kwargs in (
            ("wrong_version", {"ver_output": "blood 0.0.26 (#00000000)"}),
            ("missing_blood_dev", {"with_bdev": False}),
            ("missing_std_store", {"with_std_store": False}),
            ("symlink_blood", {"symlink_blood": True}),
            ("symlink_std_store", {"symlink_std_store": True}),
        ):
            with self.subTest(case=label):
                proc_bad, _ = run_case(**kwargs)
                self.assertNotEqual(proc_bad.returncode, 0, f"unexpected pass for {label}")

        # Verify no silent `test A && test B` chains remain in Linux bash steps (under set -e,
        # a failing LHS of `&&` is ignored).
        for jid in ("build-and-stage", "publish-release"):
            for step in self.wf["jobs"][jid]["steps"]:
                run_text = step.get("run") or ""
                self.assertNotIn(
                    "&& test ",
                    run_text,
                    f"set -e-unsafe `&& test` chain in {jid} / {step.get('name')}",
                )

    def test_linux_prefetch_verifies_host_awslc_archives_before_gates(self) -> None:
        step_script = _find_step(self.wf, "build-and-stage", "Fetch locked dependencies and run repo gates")["run"]
        env_base = self.wf["env"]

        def run_case(
            *,
            arch: str,
            cache_sha: str,
            create_ssl: bool = True,
            create_crypto: bool = True,
            symlink_dir: bool = False,
            symlink_crypto: bool = False,
        ) -> tuple[subprocess.CompletedProcess[str], list[str]]:
            with tempfile.TemporaryDirectory(prefix="relwf-fetch-") as td:
                tmp = Path(td)
                repo = tmp / "repo"
                (repo / "tools").mkdir(parents=True)
                pkg_cache = tmp / "pkg-cache"
                native_dir = pkg_cache / "native"
                native_dir.mkdir(parents=True)
                slot = native_dir / cache_sha
                if symlink_dir:
                    real_dir = tmp / "real-awslc"
                    (real_dir / "lib").mkdir(parents=True)
                    slot.symlink_to(real_dir)
                else:
                    (slot / "lib").mkdir(parents=True)
                if create_ssl:
                    (slot / "lib" / "libanomaly_awslc_ssl.a").write_bytes(b"ssl")
                if create_crypto:
                    crypto_path = slot / "lib" / "libanomaly_awslc_crypto.a"
                    if symlink_crypto:
                        real_crypto = tmp / "real-crypto.a"
                        real_crypto.write_bytes(b"crypto")
                        crypto_path.symlink_to(real_crypto)
                    else:
                        crypto_path.write_bytes(b"crypto")
                order_log = tmp / "order.txt"
                fake_bin = tmp / "bin"
                fake_bin.mkdir()
                _write_exec(
                    fake_bin / "blood",
                    f"#!/usr/bin/env bash\nprintf 'blood %s\\n' \"$*\" >> {order_log!s}\n",
                )
                _write_exec(
                    fake_bin / "python3",
                    f"#!/usr/bin/env bash\nprintf 'python3 %s\\n' \"$*\" >> {order_log!s}\n",
                )
                _write_exec(
                    repo / "tools" / "check-arch.sh",
                    f"#!/usr/bin/env bash\nprintf 'check-arch %s\\n' \"$*\" >> {order_log!s}\n",
                )
                _write_exec(
                    repo / "tools" / "check-eula.sh",
                    f"#!/usr/bin/env bash\nprintf 'check-eula %s\\n' \"$*\" >> {order_log!s}\n",
                )
                proc = subprocess.run(
                    ["bash", "-c", step_script],
                    cwd=str(repo),
                    env={
                        "PATH": f"{fake_bin}:/usr/bin:/bin",
                        "TARGET_ARCH": arch,
                        "BLOOD_PKG_CACHE": str(pkg_cache),
                        "AWSLC_LINUX_X64_SHA256": env_base["AWSLC_LINUX_X64_SHA256"],
                        "AWSLC_LINUX_ARM64_SHA256": env_base["AWSLC_LINUX_ARM64_SHA256"],
                    },
                    capture_output=True,
                    text=True,
                    check=False,
                )
                calls = order_log.read_text(encoding="utf-8").splitlines() if order_log.exists() else []
                return proc, calls

        x64_sha = env_base["AWSLC_LINUX_X64_SHA256"]
        arm64_sha = env_base["AWSLC_LINUX_ARM64_SHA256"]
        for arch, sha in (("linux-x86_64", x64_sha), ("linux-arm64", arm64_sha)):
            with self.subTest(ok_arch=arch):
                proc, calls = run_case(arch=arch, cache_sha=sha)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(
                    calls,
                    [
                        "blood pkg fetch",
                        "python3 tools/plugin_sources.py verify",
                        "check-arch --self-test",
                        "check-arch ",
                        "check-eula ",
                    ],
                )

        for label, kwargs in (
            ("wrong_arch_sha", {"arch": "linux-x86_64", "cache_sha": arm64_sha}),
            ("missing_ssl", {"arch": "linux-x86_64", "cache_sha": x64_sha, "create_ssl": False}),
            ("missing_crypto", {"arch": "linux-arm64", "cache_sha": arm64_sha, "create_crypto": False}),
            ("symlink_dir", {"arch": "linux-x86_64", "cache_sha": x64_sha, "symlink_dir": True}),
            ("symlink_crypto", {"arch": "linux-arm64", "cache_sha": arm64_sha, "symlink_crypto": True}),
            ("unsupported_arch", {"arch": "macos-arm64", "cache_sha": x64_sha}),
        ):
            with self.subTest(negative=label):
                proc, calls = run_case(**kwargs)
                self.assertNotEqual(proc.returncode, 0, f"unexpected pass for {label}")
                self.assertFalse(any(c.startswith("check-arch") for c in calls))


if __name__ == "__main__":
    unittest.main(verbosity=2)
