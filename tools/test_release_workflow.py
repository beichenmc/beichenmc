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

def _load_workflow() -> dict[str, Any]:
    raw = WORKFLOW_PATH.read_text(encoding="utf-8")
    data = yaml.safe_load(raw)
    if not isinstance(data, dict):
        raise AssertionError("release.yml did not parse to a mapping")
    return data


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
        for jid in ("build-and-stage", "publish-release"):
            for step in _load_workflow()["jobs"][jid]["steps"]:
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
                    f"bash -n failed in {jid} / {step.get('name')}: {proc.stderr}",
                )

    @classmethod
    def setUpClass(cls) -> None:
        cls.wf = _load_workflow()
        cls.meta_script = _find_step(cls.wf, "build-and-stage", "Determine release version")["run"]
        cls.pub_meta_script = _find_step(cls.wf, "publish-release", "Compute release metadata")["run"]
        cls.overwrite_script = _find_step(
            cls.wf, "publish-release", "Refuse to overwrite existing GitHub Release"
        )["run"]
        cls.create_script = _find_step(
            cls.wf, "publish-release", "Create GitHub Release without updating an existing release"
        )["run"]
        cls.cc_step_script = _find_step(cls.wf, "build-and-stage", "Configure no-RELR compiler wrapper")["run"]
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
        with tempfile.TemporaryDirectory(prefix="relwf-cc-") as td:
            tmp = Path(td)
            fake_bin = tmp / "bin"
            fake_bin.mkdir()
            gh_env = tmp / "gh_env"
            gh_env.write_text("", encoding="utf-8")
            proc = subprocess.run(
                ["bash", "-c", self.cc_step_script],
                env={"PATH": "/usr/bin:/bin", "RUNNER_TEMP": str(tmp), "GITHUB_ENV": str(gh_env)},
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(proc.returncode, 0)
            cc_path = _parse_kv(gh_env)["BLOOD_CC"]
            log_file = tmp / "clang_args.txt"
            _write_exec(
                fake_bin / "clang",
                f"#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> {log_file!s}\n",
            )
            for args in (
                ["-c", "a.c", "-o", "a.o"],
                ["-S", "a.c"],
                ["-E", "a.c"],
                ["-fsyntax-only", "a.c"],
                ["--version"],
                ["-dumpmachine"],
                ["-v"],
                ["-###"],
                ["a.o", "-o", "app"],
                ["-shared", "p.o", "-o", "p.so"],
            ):
                subprocess.run(
                    [cc_path, *args],
                    env={"PATH": f"{fake_bin}:/usr/bin:/bin"},
                    check=True,
                )
            lines = log_file.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), 10)
            for probe_line in lines[:8]:
                self.assertNotIn("-Wl,-z,nopack-relative-relocs", probe_line)
            for link_line in lines[8:]:
                self.assertIn("-Wl,-z,nopack-relative-relocs", link_line)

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

        # Positive controls for both architectures.
        self.assertEqual(run_case(machine=62, stub_machine=62).returncode, 0)
        self.assertEqual(run_case(machine=183, stub_machine=183).returncode, 0)

        # Negative controls.
        negatives = [
            ("wrong_machine", {"machine": 62, "stub_machine": 183}),
            ("elf32", {"machine": 62, "stub_machine": 62, "ei_class": 1}),
            ("dt_relr", {"machine": 62, "stub_machine": 62, "dyn_out": " 0x0000000000000024 (RELR) 0x1000\n"}),
            ("dt_relrcount", {"machine": 183, "stub_machine": 183, "dyn_out": " 0x000000006ffffff8 (RELRCOUNT) 2\n"}),
            ("sht_relr", {"machine": 183, "stub_machine": 183, "sec_out": "  [ 2] .relr.dyn RELR 0000000000001000\n"}),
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
                    self.assertEqual(argv[argv.index("--profile") + 1], "shared-openssl3")
                    self.assertEqual(argv[argv.index("--max-glibc") + 1], "2.38")
                    self.assertEqual(argv[argv.index("--plugin-set") + 1], pset)
                    if expect_sysroot:
                        self.assertIn("--aarch64-sysroot", argv)
                        self.assertEqual(argv[argv.index("--aarch64-sysroot") + 1], "/")
                    else:
                        self.assertNotIn("--aarch64-sysroot", argv)


if __name__ == "__main__":
    unittest.main(verbosity=2)
