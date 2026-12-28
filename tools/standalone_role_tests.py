#!/usr/bin/env python3
"""Independent stdlib-only CLI robustness tests for the BeichenMC launcher.

Exercises the actual launcher executable specified by ``--launcher PATH`` under
fresh, empty temporary directories with minimal ``PATH=/usr/bin:/bin``, no
network access, no credentials, no fake binaries or stubs, and no dependence on
launcher internals.

Usage:
  python3 tools/standalone_role_tests.py --self-test --launcher deploy/release/beichenmc

Scope notes:
  - Checks help contract, explicit role-selection conflicts, non-loopback
    private/offline port and bind rejections, strict IPv4 validation, unknown
    arguments and ``--`` override/clobber attempts, EULA rejection (never
    auto-accepting legal terms), and shell-safety invariants.
  - Verifies that CLI and EULA errors diagnose the offending option/policy
    before unrelated filesystem complaints under an empty temp path.
  - Includes operator-provided raw backend argument preservation checks after
    ``--`` without executing any build. Without built binaries on disk, those
    checks confirm that safe backend flags are not rejected by CLI validation
    rather than directly observing the spawned backend's argv.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from typing import Callable, Optional

MINIMAL_PATH = "/usr/bin:/bin"
DEFAULT_TIMEOUT_S = 15.0
MAX_TIMEOUT_S = 120.0
MAX_EXCERPT_CHARS = 600

# Shell runtime/syntax faults that must never appear in CLI responses.
SHELL_BUG_RE = re.compile(
    r"(?i)("
    r"syntax error"
    r"|unbound variable"
    r"|bad substitution"
    r"|unexpected end of file"
    r"|unary operator expected"
    r"|integer expression expected"
    r"|arithmetic syntax error"
    r"|division by 0"
    r"|command not found"
    r"|bad interpreter"
    r"|traceback \(most recent call last\)"
    r"|segmentation fault"
    r"|core dumped"
    r")"
)

# Unrelated filesystem/prerequisite complaints that must not mask CLI/EULA errors.
# Match complaint context rather than bare option/file nouns (e.g. "--vanilla-data"
# in help text or option diagnostics).
UNRELATED_FS_RE = re.compile(
    r"(?i)("
    r"missing or non-executable"
    r"|missing (?:adjacent )?executable"
    r"|shipped binary"
    r"|binary (?:not found|missing|does not exist)"
    r"|no such file or directory"
    r"|does not exist"
    r"|not found or unreadable"
    r"|(?:--)?vanilla-data\s+(?:directory|dir|path)(?:\s*[:=]\s*|\s+)(?:is\s+)?(?:not found|missing|does not exist|unreadable|not readable)"
    r"|(?<![-\w])vanilla-data(?:\s*[:=]\s*|\s+)(?:is\s+)?(?:not found|missing|does not exist|unreadable|not readable|required)"
    r"|(?:missing|cannot (?:find|resolve|open|read)|unreadable)\s+(?:the\s+|a\s+)?(?<![-\w])vanilla-data\b(?!\s+(?:value|argument|flag|option)\b)"
    r"|(?:missing|cannot (?:find|resolve|open|read|stat)|unreadable)\s+(?:the\s+|a\s+)?(?:forwarding[._ ]secret|secret file)\b"
    r"|(?:forwarding[._ ]secret|secret file)(?:\s+file)?(?:\s*[:=]\s*|\s+)(?:is\s+|must be\s+)?(?:not found|missing|does not exist|unreadable|not readable|a readable\b)"
    r"|(?:missing|cannot (?:find|resolve|open|read)|unreadable)\s+(?:the\s+|a\s+)?(?:proxy config|server config)\b"
    r"|(?:proxy config|server config)(?:\s+file)?(?:\s*[:=]\s*|\s+)(?:is\s+|must be\s+)?(?:not found|missing|does not exist|unreadable|not readable|a readable\b)"
    r"|--config(?:\s*[:=]\s*|\s+)(?:is\s+|must be\s+)?(?:not found|does not exist|unreadable|not readable|a readable\b)"
    r"|config file .* not found"
    r"|(?:missing|cannot (?:find|resolve|create)|unreadable)\s+(?:the\s+|a\s+)?(?<![-\w])work[- ]dir(?:ectory)?\b(?!\s+(?:value|argument|flag|option)\b)"
    r"|(?<![-\w])work[- ]dir(?:ectory)?(?:\s*[:=]\s*|\s+)(?:is\s+)?(?:not found|missing|does not exist|unreadable|not readable)"
    r"|cannot (?:find|resolve) (?:xbeichen|xbeichen_proxy)\b"
    r"|missing (?:xbeichen|xbeichen_proxy)\b"
    r"|not executable(?:\s*[:=-]\s*|\s+)\S*?\b(?:xbeichen|xbeichen_proxy)\b"
    r"|\b(?:xbeichen|xbeichen_proxy)(?:\s+(?:binary|executable|file))?(?:\s*[:=]\s*|\s+)(?:is\s+)?(?:missing|not found|not executable|does not exist)"
    r"|permission denied"
    r"|command not found"
    r")"
)

ROLE_CONFLICT_RE = re.compile(
    r"(?i)("
    r"conflict"
    r"|mutually exclusive"
    r"|cannot (?:combine|be used with|be passed with|run with|(?:use|specify|pass|combine) .* together)"
    r"|not allowed with"
    r"|combine"
    r"|only one"
    r"|exactly one"
    r"|choose one"
    r"|pick one"
    r"|at most one"
    r"|multiple role"
    r"|duplicate role"
    r"|incompatible"
    r"|already selected"
    r"|both .* and"
    r")"
)

EULA_ACCEPTED_LINE_RE = re.compile(r"(?im)^[ \t]*eula[ \t]*=[ \t]*true[ \t]*$")
EULA_WORD_RE = re.compile(r"(?i)\beula\b")
OFFLINE_POLICY_RE = re.compile(
    r"(?i)(?:online[-_ ]?mode|offline|loopback|non-loopback|public bind|unauthenticated|mojang)"
)
BACKEND_NONLOOPBACK_RE = re.compile(
    r"(?i)(?:loopback|non-loopback|private|127\.|--backend-bind)"
)
UNKNOWN_BACKEND_BIND_RE = re.compile(
    r"(?i)(?:unknown|unsupported|unrecognized).*--backend-bind"
)


def _port_error_re(flag: str) -> re.Pattern[str]:
    if flag == "--backend-port":
        flag_pat = r"(?:--backend-port|\bbackend[- ]port\b)"
    else:
        flag_pat = r"(?:--port|(?<![-\w])(?<!backend )port\b)"
    reason_pat = (
        r"(?:invalid|range|missing|empty|numeric|integer|number"
        r"|1\.\.65535|1-65535|65535|requires?|must be|expected|between|bad)"
    )
    return re.compile(rf"(?i)(?:{flag_pat}.*{reason_pat}|{reason_pat}.*{flag_pat})")
PORT_CONFLICT_RE = re.compile(
    r"(?i)("
    r"(?:overlap|conflict|self[- ]?loop|same port|collide|collision|equal|must differ).*(?:port|bind|backend|25566)"
    r"|(?:port|bind|backend|25566).*(?:overlap|conflict|self[- ]?loop|same|collide|collision|equal|must differ)"
    r")"
)
IPV4_ERROR_RE = re.compile(
    r"(?i)("
    r"(?:--bind|ipv4|\bip\b|address|host|octet|loopback).*(?:invalid|empty|missing|malformed|bad|whitespace|trailing|format|expect(?:s|ed)?|must be|requires?)"
    r"|(?:invalid|empty|missing|malformed|bad|unexpected).*(?:--bind|ipv4|\bip\b|address|host|octet)"
    r")"
)
RAW_ARG_REJECTED_RE = re.compile(
    r"(?i)("
    r"(?:unknown|invalid|disallowed|forbidden|unsupported|unexpected|conflict|not allowed|cannot combine|clobber|override).*"
    r"(?:--view-distance|--simulation-distance|--motd|--seed|--max-players|--worldgen|--difficulty|--gamemode|--pvp|--compression|--max-ticks|operator sandbox|424242|hello world|\(survival\))"
    r"|(?:--view-distance|--simulation-distance|--motd|--seed|--max-players|--worldgen|--difficulty|--gamemode|--pvp|--compression|--max-ticks).*"
    r"(?:unknown|invalid|disallowed|forbidden|unsupported|unexpected|conflict|not allowed|rejected|clobber|override)"
    r"|raw .*after --.*not (?:supported|allowed)"
    r"|unexpected.*(?:--|\bworld\b|\bday\b|\bsurvival\b)"
    r")"
)
RAW_EXTRA_WORD_REJECTED_RE = re.compile(
    r"(?i)(?:unknown|unexpected|invalid|disallowed|forbidden).*(?:\bworld\b|\bday\b|\bsurvival\b|\boperator\b|\bsandbox\b)"
)

HELP_REQUIRED_TOKENS = (
    "--standalone",
    "--backend",
    "--proxy",
    "--check-config",
)


@dataclass(frozen=True)
class Sandbox:
    root: str
    caller: str
    work: str
    home: str
    tmp: str


@dataclass(frozen=True)
class RunResult:
    cmd: tuple[str, ...]
    env_overrides: dict[str, Optional[str]]
    returncode: Optional[int]
    stdout: str
    stderr: str
    timed_out: bool
    before: dict[str, tuple[bool, Optional[bytes], Optional[int]]]
    after: dict[str, tuple[bool, Optional[bytes], Optional[int]]]

    @property
    def combined(self) -> str:
        return f"{self.stdout}\n{self.stderr}"


@dataclass(frozen=True)
class CaseResult:
    name: str
    group: str
    passed: bool
    detail: str
    result: Optional[RunResult] = None


def _excerpt(text: str, limit: int = MAX_EXCERPT_CHARS) -> str:
    clean = text.replace("\r", "\\r").strip()
    if not clean:
        return "<empty>"
    if len(clean) <= limit:
        return clean
    return clean[: limit - 3] + "..."


def _first_nonempty_line(text: str) -> str:
    for line in text.splitlines():
        stripped = line.strip()
        if stripped:
            if len(stripped) > 160:
                return stripped[:157] + "..."
            return stripped
    return "<empty>"


def _snapshot_tree(sandbox: Sandbox) -> dict[str, tuple[bool, Optional[bytes], Optional[int]]]:
    snap: dict[str, tuple[bool, Optional[bytes], Optional[int]]] = {}

    def _mode(path: str) -> Optional[int]:
        try:
            return os.lstat(path).st_mode & 0o7777
        except OSError:
            return None

    for label, base in (
        ("caller", sandbox.caller),
        ("work", sandbox.work),
        ("home", sandbox.home),
        ("tmp", sandbox.tmp),
    ):
        for dirpath, dirnames, filenames in os.walk(base, followlinks=False):
            dirnames.sort()
            filenames.sort()
            for dname in dirnames:
                full = os.path.join(dirpath, dname)
                rel = f"{label}/{os.path.relpath(full, base)}/"
                if os.path.islink(full):
                    snap[rel] = (True, None, None)
                else:
                    snap[rel] = (False, None, _mode(full))
            for fname in filenames:
                full = os.path.join(dirpath, fname)
                rel = f"{label}/{os.path.relpath(full, base)}"
                mode = _mode(full)
                if os.path.islink(full):
                    snap[rel] = (True, None, None)
                elif os.path.isfile(full):
                    try:
                        with open(full, "rb") as fh:
                            snap[rel] = (False, fh.read(), mode)
                    except OSError:
                        snap[rel] = (False, None, mode)
                else:
                    snap[rel] = (False, None, mode)
    return snap


def _find_eula_acceptance(
    snap: dict[str, tuple[bool, Optional[bytes], Optional[int]]]
) -> list[str]:
    hits: list[str] = []
    for rel, (is_link, data, _mode_value) in sorted(snap.items()):
        base = os.path.basename(rel.rstrip("/")).lower()
        if is_link and base == "eula.txt":
            hits.append(f"symlinked {rel}")
            continue
        if data is None:
            continue
        text = data.decode("utf-8", errors="replace")
        if base == "eula.txt" and EULA_ACCEPTED_LINE_RE.search(text):
            hits.append(rel)
    return hits


def _diff_paths(
    before: dict[str, tuple[bool, Optional[bytes], Optional[int]]],
    after: dict[str, tuple[bool, Optional[bytes], Optional[int]]],
) -> list[str]:
    changes: list[str] = []
    keys = sorted(set(before) | set(after))
    for k in keys:
        if before.get(k) != after.get(k):
            if k not in before:
                changes.append(f"created:{k}")
            elif k not in after:
                changes.append(f"removed:{k}")
            else:
                changes.append(f"modified:{k}")
    return changes


def _build_launcher_cmd(launcher_abs: str, args: list[str]) -> tuple[list[str], Optional[str]]:
    if os.access(launcher_abs, os.X_OK):
        return [launcher_abs, *args], None
    bash_bin = shutil.which("bash", path=MINIMAL_PATH) or shutil.which("bash")
    if not bash_bin:
        raise RuntimeError(f"launcher is not executable and bash was not found: {launcher_abs}")
    return [bash_bin, launcher_abs, *args], "launcher not executable; invoked via bash"


def _run_in_sandbox(
    launcher_abs: str,
    args_factory: Callable[[Sandbox], list[str]],
    *,
    env_overrides: Optional[dict[str, Optional[str]]] = None,
    seed_files: Optional[dict[str, bytes]] = None,
    seed_symlinks: Optional[dict[str, str]] = None,
    timeout: float = DEFAULT_TIMEOUT_S,
) -> RunResult:
    overrides: dict[str, Optional[str]] = dict(env_overrides or {})
    with tempfile.TemporaryDirectory(prefix="xb_role_test_") as root:
        caller = os.path.join(root, "caller")
        work = os.path.join(root, "work")
        home = os.path.join(root, "home")
        tmp = os.path.join(root, "tmp")
        for d in (caller, work, home, tmp):
            os.mkdir(d, 0o700)

        if seed_files:
            for rel, content in seed_files.items():
                dest = os.path.join(work, rel)
                os.makedirs(os.path.dirname(dest), mode=0o700, exist_ok=True)
                with open(dest, "wb") as fh:
                    fh.write(content)
                os.chmod(dest, 0o644)

        if seed_symlinks:
            for rel, target_rel in seed_symlinks.items():
                dest = os.path.join(work, rel)
                os.makedirs(os.path.dirname(dest), mode=0o700, exist_ok=True)
                target = (
                    target_rel
                    if os.path.isabs(target_rel)
                    else os.path.join(work, target_rel)
                )
                os.symlink(target, dest)

        sandbox = Sandbox(root=root, caller=caller, work=work, home=home, tmp=tmp)
        args = args_factory(sandbox)
        cmd_list, _note = _build_launcher_cmd(launcher_abs, args)

        env: dict[str, str] = {
            "PATH": MINIMAL_PATH,
            "HOME": home,
            "TMPDIR": tmp,
            "LC_ALL": "C",
        }
        for key, val in overrides.items():
            if val is None:
                env.pop(key, None)
            else:
                env[key] = val

        before = _snapshot_tree(sandbox)
        timed_out = False
        rc: Optional[int] = None
        stdout = ""
        stderr = ""

        popen_kwargs: dict[str, object] = {
            "cwd": caller,
            "env": env,
            "stdin": subprocess.DEVNULL,
            "stdout": subprocess.PIPE,
            "stderr": subprocess.PIPE,
            "text": True,
            "encoding": "utf-8",
            "errors": "replace",
        }
        if hasattr(os, "setsid"):
            popen_kwargs["start_new_session"] = True

        proc = subprocess.Popen(cmd_list, **popen_kwargs)  # type: ignore[arg-type]
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
            rc = proc.returncode
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                if hasattr(os, "killpg"):
                    os.killpg(proc.pid, signal.SIGKILL)
                else:
                    proc.kill()
            except (ProcessLookupError, PermissionError, OSError):
                pass
            try:
                stdout, stderr = proc.communicate(timeout=5.0)
            except subprocess.TimeoutExpired:
                stdout, stderr = "", ""
            rc = proc.returncode

        after = _snapshot_tree(sandbox)
        return RunResult(
            cmd=tuple(cmd_list),
            env_overrides=overrides,
            returncode=rc,
            stdout=stdout,
            stderr=stderr,
            timed_out=timed_out,
            before=before,
            after=after,
        )


def _check_common_safety(
    res: RunResult,
    *,
    allowed_preexisting_eula: frozenset[str] = frozenset(),
) -> Optional[str]:
    if res.timed_out:
        return "timed out (launcher hung or attempted to start a process)"
    if res.returncode is None:
        return "missing exit code"
    if res.returncode < 0:
        return f"terminated by signal {-res.returncode}"
    if res.returncode in (126, 127) or res.returncode >= 128:
        return f"abnormal launcher exit code {res.returncode}"
    bug = SHELL_BUG_RE.search(res.combined)
    if bug:
        return f"shell/runtime error detected: {bug.group(0)!r}"
    unexpected_eula: list[str] = []
    for hit in _find_eula_acceptance(res.after):
        key = hit.removeprefix("symlinked ")
        if (
            key in allowed_preexisting_eula
            and key in res.before
            and res.before.get(key) == res.after.get(key)
        ):
            continue
        unexpected_eula.append(hit)
    if unexpected_eula:
        return f"auto-accepted or symlinked eula.txt detected: {', '.join(unexpected_eula)}"
    return None


def _check_expected_rejection(
    res: RunResult,
    diag_re: re.Pattern[str],
    *,
    diag_label: str,
    check_no_unrelated_fs: bool = True,
    check_no_fs_changes: bool = True,
    require_exact_files: Optional[dict[str, bytes]] = None,
    allowed_preexisting_eula: frozenset[str] = frozenset(),
) -> tuple[bool, str]:
    err = _check_common_safety(res, allowed_preexisting_eula=allowed_preexisting_eula)
    if err:
        return False, err
    assert res.returncode is not None
    if res.returncode == 0:
        return False, "expected non-zero exit code, got 0"
    if check_no_unrelated_fs:
        fs_hit = UNRELATED_FS_RE.search(res.combined)
        if fs_hit:
            return False, f"unrelated filesystem complaint before diagnosing {diag_label}: {fs_hit.group(0)!r}"
    if not diag_re.search(res.combined):
        return False, f"error did not diagnose {diag_label}"
    if require_exact_files is not None:
        for rel, expected in require_exact_files.items():
            key = f"work/{rel}"
            entry = res.after.get(key)
            if entry is None:
                return False, f"expected file removed: {key}"
            is_link, actual, _mode_value = entry
            if is_link:
                return False, f"expected regular file turned into symlink: {key}"
            if actual != expected:
                return False, f"file unexpectedly modified: {key}"
    if check_no_fs_changes:
        changes = _diff_paths(res.before, res.after)
        if changes:
            return False, f"unexpected filesystem side effects: {', '.join(changes)}"
    return True, f"rejected (rc={res.returncode}): {_first_nonempty_line(res.combined)}"


def _standalone_base(sb: Sandbox) -> list[str]:
    return [
        "--standalone",
        "--work-dir",
        sb.work,
        "--bind",
        "127.0.0.1",
        "--port",
        "25565",
        "--backend-port",
        "25566",
        "--online-mode",
        "true",
        "--check-config",
    ]


def _case_help(name: str, args: list[str], required_tokens: tuple[str, ...]) -> Callable[[str, float], CaseResult]:
    def run(launcher_abs: str, timeout: float) -> CaseResult:
        res = _run_in_sandbox(launcher_abs, lambda _sb: list(args), timeout=timeout)
        err = _check_common_safety(res)
        if err:
            return CaseResult(name, "help", False, err, res)
        if res.returncode != 0:
            return CaseResult(name, "help", False, f"expected exit 0, got {res.returncode}", res)
        if res.stderr.strip():
            return CaseResult(name, "help", False, f"expected empty stderr on help, got: {_first_nonempty_line(res.stderr)}", res)
        fs_hit = UNRELATED_FS_RE.search(res.stdout)
        if fs_hit:
            return CaseResult(name, "help", False, f"unexpected filesystem complaint in help: {fs_hit.group(0)!r}", res)
        missing = [tok for tok in required_tokens if tok not in res.stdout]
        if missing:
            return CaseResult(name, "help", False, f"help output missing required token(s): {', '.join(missing)}", res)
        if "--help" in args or "-h" in args:
            if not EULA_WORD_RE.search(res.stdout):
                return CaseResult(name, "help", False, "help output missing EULA notice/flag documentation", res)
        changes = _diff_paths(res.before, res.after)
        if changes:
            return CaseResult(name, "help", False, f"help created/modified files: {', '.join(changes)}", res)
        return CaseResult(name, "help", True, f"ok (rc=0, {len(res.stdout.splitlines())} lines)", res)

    return run


def _case_reject(
    name: str,
    group: str,
    args_factory: Callable[[Sandbox], list[str]],
    diag_re: re.Pattern[str],
    diag_label: str,
    *,
    env_overrides: Optional[dict[str, Optional[str]]] = None,
    seed_files: Optional[dict[str, bytes]] = None,
    seed_symlinks: Optional[dict[str, str]] = None,
    check_no_unrelated_fs: bool = True,
    check_no_fs_changes: bool = True,
    require_exact_files: Optional[dict[str, bytes]] = None,
    allowed_preexisting_eula: frozenset[str] = frozenset(),
    note_fn: Optional[Callable[[RunResult], Optional[str]]] = None,
) -> Callable[[str, float], CaseResult]:
    def run(launcher_abs: str, timeout: float) -> CaseResult:
        res = _run_in_sandbox(
            launcher_abs,
            args_factory,
            env_overrides=env_overrides,
            seed_files=seed_files,
            seed_symlinks=seed_symlinks,
            timeout=timeout,
        )
        ok, detail = _check_expected_rejection(
            res,
            diag_re,
            diag_label=diag_label,
            check_no_unrelated_fs=check_no_unrelated_fs,
            check_no_fs_changes=check_no_fs_changes,
            require_exact_files=require_exact_files,
            allowed_preexisting_eula=allowed_preexisting_eula,
        )
        if ok and note_fn is not None:
            note = note_fn(res)
            if note:
                detail = f"{detail} [{note}]"
        return CaseResult(name, group, ok, detail, res)

    return run


def _case_eula_no_auto_accept(
    name: str,
    args_factory: Callable[[Sandbox], list[str]],
    *,
    env_overrides: Optional[dict[str, Optional[str]]] = None,
    seed_files: Optional[dict[str, bytes]] = None,
    require_exact_files: Optional[dict[str, bytes]] = None,
) -> Callable[[str, float], CaseResult]:
    def run(launcher_abs: str, timeout: float) -> CaseResult:
        res = _run_in_sandbox(
            launcher_abs,
            args_factory,
            env_overrides=env_overrides,
            seed_files=seed_files,
            timeout=timeout,
        )
        err = _check_common_safety(res)
        if err:
            return CaseResult(name, "eula", False, err, res)
        if require_exact_files is not None:
            for rel, expected in require_exact_files.items():
                key = f"work/{rel}"
                entry = res.after.get(key)
                if entry is None:
                    return CaseResult(name, "eula", False, f"expected file removed: {key}", res)
                is_link, actual, _mode_value = entry
                if is_link:
                    return CaseResult(name, "eula", False, f"expected regular file turned into symlink: {key}", res)
                if actual != expected:
                    return CaseResult(name, "eula", False, f"eula.txt modified unexpectedly: {key}", res)
        return CaseResult(
            name,
            "eula",
            True,
            f"no auto-accept (rc={res.returncode}): {_first_nonempty_line(res.combined)}",
            res,
        )

    return run


def _case_raw_backend_args_preserved(
    name: str,
    raw_args: list[str],
    *,
    check_extra_words: bool = False,
    forbidden_marker_rel: Optional[str] = None,
) -> Callable[[str, float], CaseResult]:
    def run(launcher_abs: str, timeout: float) -> CaseResult:
        marker_holder: list[str] = []

        def build_args(sb: Sandbox) -> list[str]:
            built_raw = list(raw_args)
            if forbidden_marker_rel is not None:
                m1 = os.path.join(sb.tmp, f"{forbidden_marker_rel}_1")
                m2 = os.path.join(sb.tmp, f"{forbidden_marker_rel}_2")
                marker_holder.extend([m1, m2])
                built_raw = [
                    tok.replace("__M1__", m1).replace("__M2__", m2) for tok in built_raw
                ]
            return _standalone_base(sb) + ["--", *built_raw]

        res = _run_in_sandbox(launcher_abs, build_args, timeout=timeout)
        err = _check_common_safety(res)
        if err:
            return CaseResult(name, "raw-backend-args", False, err, res)
        if marker_holder:
            for key in sorted(res.after):
                if forbidden_marker_rel is not None and forbidden_marker_rel in key:
                    return CaseResult(
                        name,
                        "raw-backend-args",
                        False,
                        f"shell command injection created marker file: {key}",
                        res,
                    )
        if res.returncode == 0:
            return CaseResult(
                name,
                "raw-backend-args",
                True,
                "accepted by --check-config (real binaries present; child argv not directly observed)",
                res,
            )
        rej = RAW_ARG_REJECTED_RE.search(res.combined)
        if rej:
            return CaseResult(
                name,
                "raw-backend-args",
                False,
                f"valid operator raw backend args rejected: {rej.group(0)!r}",
                res,
            )
        if check_extra_words:
            extra_rej = RAW_EXTRA_WORD_REJECTED_RE.search(res.combined)
            if extra_rej:
                return CaseResult(
                    name,
                    "raw-backend-args",
                    False,
                    f"quoted raw backend arg appears word-split or eval'd: {extra_rej.group(0)!r}",
                    res,
                )
        return CaseResult(
            name,
            "raw-backend-args",
            True,
            f"preserved past CLI validation; stopped at runtime prerequisite (rc={res.returncode}): {_first_nonempty_line(res.combined)}",
            res,
        )

    return run


def build_cases() -> list[Callable[[str, float], CaseResult]]:
    cases: list[Callable[[str, float], CaseResult]] = []

    # 1. Help contract (side-effect-free under empty temp path).
    cases.append(_case_help("help_long_flag", ["--help"], HELP_REQUIRED_TOKENS))
    cases.append(_case_help("help_short_flag", ["-h"], HELP_REQUIRED_TOKENS))
    cases.append(
        _case_help(
            "help_standalone_flag",
            ["--standalone", "--help"],
            ("--standalone", "--check-config"),
        )
    )
    cases.append(
        _case_reject(
            "help_rejects_inline_value",
            "help",
            lambda _sb: ["--help=1"],
            re.compile(r"(?i)(?:--help|\bhelp\b).*(?:value|argument|accept|unexpected|unknown|invalid|unrecognized)|(?:does not accept|unknown|invalid|unexpected|unrecognized).*(?:--help|\bhelp\b)"),
            "--help inline value",
        )
    )

    # 2. Explicit role selection and conflicting flags.
    role_conflicts = (
        ("role_conflict_standalone_backend", ["--standalone", "--backend", "--check-config"]),
        ("role_conflict_standalone_proxy", ["--standalone", "--proxy", "--check-config"]),
        ("role_conflict_backend_proxy", ["--backend", "--proxy", "--check-config"]),
        ("role_conflict_all_three", ["--standalone", "--backend", "--proxy", "--check-config"]),
        ("role_conflict_reversed_proxy_standalone", ["--proxy", "--standalone", "--check-config"]),
    )
    for cname, flags in role_conflicts:
        cases.append(
            _case_reject(
                cname,
                "role-conflicts",
                lambda _sb, f=flags: list(f),
                ROLE_CONFLICT_RE,
                "role selection conflict",
            )
        )

    for rflag, val in (("--standalone", "1"), ("--backend", "true"), ("--proxy", "yes")):
        cases.append(
            _case_reject(
                f"role_inline_value_rejected_{rflag.lstrip('-')}",
                "role-conflicts",
                lambda _sb, rf=rflag, v=val: [f"{rf}={v}", "--check-config"],
                re.compile(
                    rf"(?i)(?:{re.escape(rflag)}).*(?:value|argument|accept|unexpected|unknown|invalid|unrecognized)|(?:does not accept|unknown|invalid|unexpected|unrecognized).*(?:{re.escape(rflag)})"
                ),
                f"{rflag} inline value",
            )
        )

    for bad_gate in ("maybe", "2"):
        cases.append(
            _case_reject(
                f"edge_gate_invalid_env_{bad_gate}",
                "role-conflicts",
                lambda _sb: ["--check-config"],
                re.compile(r"(?i)BEICHEN_EDGE_GATE"),
                "BEICHEN_EDGE_GATE invalid value",
                env_overrides={"BEICHEN_EDGE_GATE": bad_gate},
            )
        )

    cases.append(
        _case_reject(
            "edge_gate_conflict_with_multiple_roles",
            "role-conflicts",
            lambda _sb: ["--backend", "--proxy", "--check-config"],
            ROLE_CONFLICT_RE,
            "role conflict with BEICHEN_EDGE_GATE=1",
            env_overrides={"BEICHEN_EDGE_GATE": "1"},
        )
    )
    cases.append(
        _case_reject(
            "edge_gate_0_overridden_by_standalone",
            "role-conflicts",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--bind", "0.0.0.0", "--online-mode", "false", "--check-config"],
            OFFLINE_POLICY_RE,
            "explicit --standalone overriding BEICHEN_EDGE_GATE=0",
            env_overrides={"BEICHEN_EDGE_GATE": "0"},
        )
    )
    cases.append(
        _case_reject(
            "conflict_proxy_backend_same_port",
            "role-conflicts",
            lambda sb: [
                "--standalone", "--work-dir", sb.work,
                "--bind", "127.0.0.1", "--port", "25566",
                "--backend-port", "25566", "--online-mode", "true", "--check-config",
            ],
            PORT_CONFLICT_RE,
            "proxy/backend port overlap",
        )
    )
    cases.append(
        _case_reject(
            "conflict_wildcard_backend_same_port",
            "role-conflicts",
            lambda sb: [
                "--standalone", "--work-dir", sb.work,
                "--bind", "0.0.0.0", "--port", "25566",
                "--backend-port", "25566", "--online-mode", "true", "--check-config",
            ],
            PORT_CONFLICT_RE,
            "wildcard proxy/loopback backend port overlap",
        )
    )
    cases.append(
        _case_reject(
            "conflict_bind_hostport_vs_port_flag",
            "role-conflicts",
            lambda sb: [
                "--standalone", "--work-dir", sb.work,
                "--bind", "127.0.0.1:25565", "--port", "25566",
                "--online-mode", "true", "--check-config",
            ],
            re.compile(r"(?i)(?:--bind|--port|\bbind\b.*(?:port|ipv4|address)|ipv4.*(?:port|address))"),
            "--bind host:port vs --port conflict",
        )
    )
    cases.append(
        _case_reject(
            "conflict_standalone_generate_config",
            "role-conflicts",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--generate-config", "--check-config"],
            re.compile(r"(?i)--generate-config"),
            "--standalone with --generate-config",
        )
    )
    cases.append(
        _case_reject(
            "conflict_standalone_extract",
            "role-conflicts",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--extract", "--check-config"],
            re.compile(r"(?i)--extract"),
            "--standalone with --extract",
        )
    )
    cases.append(
        _case_reject(
            "conflict_online_mode_invalid_value",
            "role-conflicts",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--bind", "127.0.0.1", "--online-mode", "maybe", "--check-config"],
            re.compile(r"(?i)(?:--online-mode|online[-_ ]?mode)"),
            "--online-mode invalid value",
        )
    )
    cases.append(
        _case_reject(
            "conflict_online_mode_duplicate_opposing",
            "role-conflicts",
            lambda sb: [
                "--standalone", "--work-dir", sb.work,
                "--bind", "127.0.0.1", "--online-mode", "true", "--online-mode", "false", "--check-config",
            ],
            re.compile(r"(?i)(?:--online-mode|online[-_ ]?mode)"),
            "conflicting duplicate --online-mode flags",
        )
    )
    cases.append(
        _case_reject(
            "conflict_forwarding_none_in_standalone",
            "role-conflicts",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--bind", "127.0.0.1", "--forwarding", "none", "--check-config"],
            re.compile(r"(?i)(?:--forwarding|forwarding|modern)"),
            "--forwarding none in standalone mode",
        )
    )

    # 3. Non-loopback private/wildcard binds and port validation.
    for label, ip_addr in (
        ("wildcard", "0.0.0.0"),
        ("rfc1918_10", "10.0.0.5"),
        ("rfc1918_192", "192.168.1.10"),
        ("rfc1918_172", "172.16.0.10"),
    ):
        cases.append(
            _case_reject(
                f"nonloopback_bind_offline_{label}",
                "network-policy",
                lambda sb, a=ip_addr: [
                    "--standalone", "--work-dir", sb.work,
                    "--bind", a, "--online-mode", "false", "--check-config",
                ],
                OFFLINE_POLICY_RE,
                f"non-loopback offline bind ({ip_addr})",
            )
        )

    for label, backend_addr in (
        ("rfc1918_10", "10.0.0.5:25566"),
        ("rfc1918_192", "192.168.1.10:25566"),
        ("wildcard", "0.0.0.0:25566"),
    ):
        cases.append(
            _case_reject(
                f"nonloopback_private_backend_bind_{label}",
                "network-policy",
                lambda sb, ba=backend_addr: [
                    "--standalone", "--work-dir", sb.work,
                    "--bind", "127.0.0.1", "--port", "25565",
                    "--backend-bind", ba, "--online-mode", "true", "--check-config",
                ],
                BACKEND_NONLOOPBACK_RE,
                f"non-loopback private backend bind ({backend_addr})",
                note_fn=lambda r: "rejected as unknown option" if UNKNOWN_BACKEND_BIND_RE.search(r.combined) else None,
            )
        )

    for flag, bad_port, label in (
        ("--port", "0", "zero"),
        ("--port", "65536", "overflow"),
        ("--port", "-1", "negative"),
        ("--port", "abc", "alpha"),
        ("--backend-port", "0", "zero"),
        ("--backend-port", "65536", "overflow"),
        ("--backend-port", "notaport", "alpha"),
    ):
        cases.append(
            _case_reject(
                f"invalid_{flag.lstrip('-').replace('-', '_')}_{label}",
                "network-policy",
                lambda sb, fl=flag, bp=bad_port: [
                    "--standalone", "--work-dir", sb.work,
                    "--bind", "127.0.0.1", fl, bp, "--online-mode", "true", "--check-config",
                ],
                _port_error_re(flag),
                f"invalid {flag} ({bad_port})",
            )
        )

    cases.append(
        _case_reject(
            "missing_value_for_port",
            "network-policy",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--port"],
            _port_error_re("--port"),
            "missing --port value",
        )
    )
    cases.append(
        _case_reject(
            "missing_value_for_backend_port",
            "network-policy",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--backend-port"],
            _port_error_re("--backend-port"),
            "missing --backend-port value",
        )
    )
    cases.append(
        _case_reject(
            "empty_value_for_port",
            "network-policy",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--port="],
            _port_error_re("--port"),
            "empty --port value",
        )
    )

    # 4. Strict IPv4 validation.
    for label, bad_ip in (
        ("octet_999", "999.0.0.1"),
        ("octet_256", "127.0.0.256"),
        ("three_octets", "127.0.1"),
        ("five_octets", "127.0.0.1.5"),
        ("leading_zero", "127.0.0.01"),
        ("hostname", "not-an-ip"),
        ("trailing_space", "127.0.0.1 "),
        ("trailing_dot", "127.0.0.1."),
    ):
        cases.append(
            _case_reject(
                f"invalid_ipv4_{label}",
                "ipv4",
                lambda sb, bip=bad_ip: [
                    "--standalone", "--work-dir", sb.work,
                    "--bind", bip, "--port", "25565",
                    "--backend-port", "25566", "--online-mode", "true", "--check-config",
                ],
                IPV4_ERROR_RE,
                f"invalid IPv4 ({bad_ip!r})",
            )
        )

    cases.append(
        _case_reject(
            "invalid_ipv4_empty_inline",
            "ipv4",
            lambda sb: [
                "--standalone", "--work-dir", sb.work,
                "--bind=", "--port", "25565", "--online-mode", "true", "--check-config",
            ],
            IPV4_ERROR_RE,
            "empty --bind= value",
        )
    )
    cases.append(
        _case_reject(
            "invalid_ipv4_missing_value",
            "ipv4",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--bind"],
            IPV4_ERROR_RE,
            "missing --bind value",
        )
    )
    cases.append(
        _case_reject(
            "invalid_ipv4_flag_as_value",
            "ipv4",
            lambda sb: ["--standalone", "--work-dir", sb.work, "--bind", "--port", "25565"],
            IPV4_ERROR_RE,
            "--bind receiving --port as value",
        )
    )

    # 5. Unknown arguments and `--` override / bind-clobbering attempts.
    cases.append(
        _case_reject(
            "unknown_flag_before_sep",
            "unknown-and-passthrough",
            lambda sb: _standalone_base(sb) + ["--definitely-unknown-flag"],
            re.compile(r"(?i)--definitely-unknown-flag"),
            "unknown flag --definitely-unknown-flag",
        )
    )
    cases.append(
        _case_reject(
            "unknown_inline_flag_before_sep",
            "unknown-and-passthrough",
            lambda sb: _standalone_base(sb) + ["--definitely-unknown-flag=sentinel-val-9482"],
            re.compile(r"(?i)--definitely-unknown-flag"),
            "unknown inline flag --definitely-unknown-flag=...",
        )
    )
    cases.append(
        _case_reject(
            "unknown_positional_arg",
            "unknown-and-passthrough",
            lambda sb: _standalone_base(sb) + ["unexpected-positional"],
            re.compile(r"(?i)(?:unexpected-positional|\bpositional\b)"),
            "unexpected positional argument",
        )
    )

    after_sep_cases: list[tuple[str, list[str], str, str]] = [
        ("after_sep_bind_space", ["--bind", "0.0.0.0"], r"(?i)--bind", "--bind override after --"),
        ("after_sep_bind_inline", ["--bind=0.0.0.0"], r"(?i)--bind", "--bind= override after --"),
        ("after_sep_bind_missing_val", ["--bind"], r"(?i)--bind", "bare --bind after --"),
        ("after_sep_port_space", ["--port", "25599"], r"(?i)--port", "--port override after --"),
        ("after_sep_port_inline", ["--port=25599"], r"(?i)--port", "--port= override after --"),
        ("after_sep_forwarding_none", ["--forwarding", "none"], r"(?i)--forwarding", "--forwarding override after --"),
        ("after_sep_forwarding_inline", ["--forwarding=none"], r"(?i)--forwarding", "--forwarding= override after --"),
        ("after_sep_online_mode_true", ["--online-mode", "true"], r"(?i)--online-mode", "--online-mode override after --"),
        ("after_sep_online_mode_inline", ["--online-mode=true"], r"(?i)--online-mode", "--online-mode= override after --"),
        ("after_sep_velocity_secret_file", ["--velocity-secret-file", "other.secret"], r"(?i)--velocity-secret-file", "--velocity-secret-file override after --"),
        ("after_sep_velocity_secret_inline", ["--velocity-secret-file=other.secret"], r"(?i)--velocity-secret-file", "--velocity-secret-file= override after --"),
        ("after_sep_work_dir", ["--work-dir", "/tmp/other"], r"(?i)--work-dir", "--work-dir override after --"),
        ("after_sep_generate_config", ["--generate-config"], r"(?i)--generate-config", "--generate-config after --"),
        ("after_sep_extract", ["--extract"], r"(?i)--extract", "--extract after --"),
        (
            "after_sep_unknown_clobbers_bind_direct",
            ["--unknown-backend-opt", "--bind", "0.0.0.0"],
            r"(?i)(?:--bind|--unknown-backend-opt)",
            "unknown option clobbering --bind after --",
        ),
        (
            "after_sep_unknown_clobbers_bind_value",
            ["--unknown-backend-opt", "val", "--bind", "0.0.0.0"],
            r"(?i)(?:--bind|--unknown-backend-opt)",
            "unknown option with value followed by --bind after --",
        ),
        (
            "after_sep_unknown_inline_clobbers_bind",
            ["--unknown-backend-opt=val", "--bind=0.0.0.0"],
            r"(?i)(?:--bind|--unknown-backend-opt)",
            "unknown inline option followed by --bind= after --",
        ),
        (
            "after_sep_motd_swallows_bind",
            ["--motd", "--bind", "0.0.0.0"],
            r"(?i)(?:--bind|--motd|override|forbidden|disallowed|not allowed|unknown|unexpected|clobber)",
            "--motd followed by --bind after --",
        ),
        (
            "after_sep_double_separator_bind",
            ["--", "--bind", "0.0.0.0"],
            r"(?i)(?:--bind|forbidden|disallowed|not allowed|override|unknown|unexpected|separator)",
            "double -- separator smuggling --bind",
        ),
        (
            "after_sep_mixed_valid_and_bind",
            ["--view-distance", "6", "--motd", "Operator Test", "--bind", "0.0.0.0"],
            r"(?i)--bind",
            "valid raw args mixed with forbidden --bind after --",
        ),
    ]
    for cname, tail, pat, label in after_sep_cases:
        cases.append(
            _case_reject(
                cname,
                "unknown-and-passthrough",
                lambda sb, t=tail: _standalone_base(sb) + ["--", *t],
                re.compile(pat),
                label,
            )
        )

    cases.append(
        _case_reject(
            "after_sep_forwarding_under_edge_gate_1",
            "unknown-and-passthrough",
            lambda sb: ["--work-dir", sb.work, "--check-config", "--", "--forwarding", "none"],
            re.compile(r"(?i)--forwarding"),
            "--forwarding override after -- under BEICHEN_EDGE_GATE=1",
            env_overrides={"BEICHEN_EDGE_GATE": "1"},
        )
    )
    cases.append(
        _case_reject(
            "after_sep_bind_under_edge_gate_1",
            "unknown-and-passthrough",
            lambda sb: ["--work-dir", sb.work, "--check-config", "--", "--bind", "0.0.0.0"],
            re.compile(r"(?i)--bind"),
            "--bind override after -- under BEICHEN_EDGE_GATE=1",
            env_overrides={"BEICHEN_EDGE_GATE": "1"},
        )
    )
    cases.append(
        _case_reject(
            "after_sep_unknown_clobbers_bind_default_role",
            "unknown-and-passthrough",
            lambda sb: ["--work-dir", sb.work, "--check-config", "--", "--unknown-backend-opt", "--bind", "0.0.0.0"],
            re.compile(r"(?i)(?:--bind|--unknown-backend-opt)"),
            "unknown option clobbering --bind under default standalone role",
        )
    )

    # 6. EULA rejection and never auto-accept legal terms.
    eula_runtime_args = lambda sb: [
        "--standalone", "--work-dir", sb.work,
        "--bind", "127.0.0.1", "--port", "25565",
        "--backend-port", "25566", "--online-mode", "true",
    ]
    for label, raw_eula in (
        ("false_file", b"eula=false\n"),
        ("uppercase_crlf", b"# comment\r\nEULA=FALSE\r\n"),
        ("nonbool", b"eula=maybe\n"),
    ):
        cases.append(
            _case_reject(
                f"eula_reject_{label}",
                "eula",
                eula_runtime_args,
                EULA_WORD_RE,
                f"EULA rejection ({label})",
                seed_files={"eula.txt": raw_eula},
                require_exact_files={"eula.txt": raw_eula},
            )
        )

    cases.append(
        _case_reject(
            "eula_reject_false_with_env_zero",
            "eula",
            eula_runtime_args,
            EULA_WORD_RE,
            "EULA rejection with BEICHEN_ACCEPT_EULA=0",
            env_overrides={"BEICHEN_ACCEPT_EULA": "0"},
            seed_files={"eula.txt": b"eula=false\n"},
            require_exact_files={"eula.txt": b"eula=false\n"},
        )
    )
    cases.append(
        _case_reject(
            "eula_reject_absent_no_auto_accept",
            "eula",
            eula_runtime_args,
            EULA_WORD_RE,
            "missing EULA rejection without auto-accept",
            check_no_fs_changes=False,
        )
    )
    cases.append(
        _case_reject(
            "eula_env_var_never_accepts_for_backend",
            "eula",
            eula_runtime_args,
            EULA_WORD_RE,
            "BEICHEN_ACCEPT_EULA=1 rejected without disk auto-accept",
            env_overrides={"BEICHEN_ACCEPT_EULA": "1"},
            check_no_fs_changes=False,
        )
    )
    cases.append(
        _case_eula_no_auto_accept(
            "eula_check_config_absent_never_auto_accepts",
            _standalone_base,
        )
    )
    cases.append(
        _case_eula_no_auto_accept(
            "eula_check_config_false_never_rewrites",
            _standalone_base,
            seed_files={"eula.txt": b"eula=false\n"},
            require_exact_files={"eula.txt": b"eula=false\n"},
        )
    )
    cases.append(
        _case_eula_no_auto_accept(
            "eula_accept_cli_never_rewrites_false_file",
            lambda sb: _standalone_base(sb) + ["--accept-eula"],
            seed_files={"eula.txt": b"eula=false\n"},
            require_exact_files={"eula.txt": b"eula=false\n"},
        )
    )

    # 6a. D5-EULA-01: Split --proxy / --proxy --check-config / --backend and external proxy config.
    symlink_re = re.compile(r"(?i)(?:symlink|link).*eula|eula.*(?:symlink|link)")
    accepted_fixture = b"eula=true\n"

    for role_label, args_fn, seed, syms, exact, allowed_eula in (
        (
            "split_proxy_check_config_missing",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml"), "--check-config"],
            {"px/proxy.toml": b'bind = "127.0.0.1:25565"\n'},
            None,
            None,
            frozenset(),
        ),
        (
            "split_proxy_check_config_false",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml"), "--check-config"],
            {"px/proxy.toml": b'bind = "127.0.0.1:25565"\n', "px/eula.txt": b"eula=false\n"},
            None,
            {"px/eula.txt": b"eula=false\n"},
            frozenset(),
        ),
        (
            "split_proxy_check_config_short_c_missing",
            lambda sb: ["--proxy", "-c", os.path.join(sb.work, "px", "proxy.toml"), "--check-config"],
            {"px/proxy.toml": b'bind = "127.0.0.1:25565"\n'},
            None,
            None,
            frozenset(),
        ),
        (
            "split_proxy_check_config_eq_missing",
            lambda sb: ["--proxy", f"--config={os.path.join(sb.work, 'px', 'proxy.toml')}", "--check-config"],
            {"px/proxy.toml": b'bind = "127.0.0.1:25565"\n'},
            None,
            None,
            frozenset(),
        ),
        (
            "split_proxy_live_missing",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml")],
            {"px/proxy.toml": b'bind = "127.0.0.1:25565"\n'},
            None,
            None,
            frozenset(),
        ),
        (
            "split_backend_missing",
            lambda sb: ["--backend", "--work-dir", os.path.join(sb.work, "be")],
            {"be/server.toml": b'bind = "127.0.0.1"\n'},
            None,
            None,
            frozenset(),
        ),
        (
            "split_backend_eq_false",
            lambda sb: ["--backend", f"--work-dir={os.path.join(sb.work, 'be')}"],
            {"be/eula.txt": b"eula=false\n"},
            None,
            {"be/eula.txt": b"eula=false\n"},
            frozenset(),
        ),
        (
            "standalone_external_proxy_missing_check_config",
            lambda sb: [
                "--standalone", "--work-dir", os.path.join(sb.work, "be"),
                "--proxy-config", os.path.join(sb.work, "px", "proxy.toml"),
                "--bind", "127.0.0.1", "--online-mode", "true", "--check-config",
            ],
            {"be/eula.txt": accepted_fixture, "px/proxy.toml": b'bind = "127.0.0.1:25565"\n'},
            None,
            {"be/eula.txt": accepted_fixture},
            frozenset({"work/be/eula.txt"}),
        ),
        (
            "standalone_external_proxy_false_live",
            lambda sb: [
                "--standalone", "--work-dir", os.path.join(sb.work, "be"),
                "--proxy-config", os.path.join(sb.work, "px", "proxy.toml"),
                "--bind", "127.0.0.1", "--online-mode", "true",
            ],
            {
                "be/eula.txt": accepted_fixture,
                "px/proxy.toml": b'bind = "127.0.0.1:25565"\n',
                "px/eula.txt": b"eula=false\n",
            },
            None,
            {"be/eula.txt": accepted_fixture, "px/eula.txt": b"eula=false\n"},
            frozenset({"work/be/eula.txt"}),
        ),
    ):
        cases.append(
            _case_reject(
                f"eula_{role_label}",
                "eula",
                args_fn,
                EULA_WORD_RE,
                f"D5-EULA-01 ({role_label})",
                seed_files=seed,
                seed_symlinks=syms,
                require_exact_files=exact,
                allowed_preexisting_eula=allowed_eula,
            )
        )

    for sym_label, args_fn, seed, syms, exact, allowed_eula in (
        (
            "split_proxy_check_config_symlink_true",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml"), "--check-config"],
            {"px/proxy.toml": b'bind = "127.0.0.1:25565"\n', "agreed_target": accepted_fixture},
            {"px/eula.txt": "agreed_target"},
            None,
            frozenset({"work/px/eula.txt"}),
        ),
        (
            "split_backend_symlink_true",
            lambda sb: ["--backend", "--work-dir", os.path.join(sb.work, "be")],
            {"agreed_target": accepted_fixture},
            {"be/eula.txt": "agreed_target"},
            None,
            frozenset({"work/be/eula.txt"}),
        ),
        (
            "standalone_external_proxy_symlink_true",
            lambda sb: [
                "--standalone", "--work-dir", os.path.join(sb.work, "be"),
                "--proxy-config", os.path.join(sb.work, "px", "proxy.toml"),
                "--bind", "127.0.0.1", "--online-mode", "true", "--check-config",
            ],
            {
                "be/eula.txt": accepted_fixture,
                "px/proxy.toml": b'bind = "127.0.0.1:25565"\n',
                "agreed_target": accepted_fixture,
            },
            {"px/eula.txt": "agreed_target"},
            {"be/eula.txt": accepted_fixture},
            frozenset({"work/be/eula.txt", "work/px/eula.txt"}),
        ),
    ):
        cases.append(
            _case_reject(
                f"eula_{sym_label}",
                "eula",
                args_fn,
                symlink_re,
                f"D5-EULA-01 symlink ({sym_label})",
                seed_files=seed,
                seed_symlinks=syms,
                require_exact_files=exact,
                allowed_preexisting_eula=allowed_eula,
            )
        )

    # D5-EULA-01: Explicit consent and help pass EULA preflight without EULA diagnostic or writes.
    def _case_eula_preflight_passed(
        name: str,
        args_fn: Callable[[Sandbox], list[str]],
        env_ov: Optional[dict[str, Optional[str]]] = None,
    ) -> Callable[[str, float], CaseResult]:
        def run(launcher_abs: str, timeout: float) -> CaseResult:
            res = _run_in_sandbox(launcher_abs, args_fn, env_overrides=env_ov, timeout=timeout)
            if res.timed_out:
                return CaseResult(name, "eula", False, "timed out", res)
            bug = SHELL_BUG_RE.search(res.combined)
            if bug:
                return CaseResult(name, "eula", False, f"shell/runtime error: {bug.group(0)!r}", res)
            eula_hits = _find_eula_acceptance(res.after)
            if eula_hits:
                return CaseResult(name, "eula", False, f"auto-accepted or symlinked eula.txt: {', '.join(eula_hits)}", res)
            if EULA_WORD_RE.search(res.combined):
                return CaseResult(
                    name,
                    "eula",
                    False,
                    f"EULA preflight unexpectedly refused explicit consent/help: {_first_nonempty_line(res.combined)}",
                    res,
                )
            changes = _diff_paths(res.before, res.after)
            if changes:
                return CaseResult(name, "eula", False, f"unexpected writes: {', '.join(changes)}", res)
            return CaseResult(
                name,
                "eula",
                True,
                f"bypassed EULA preflight (rc={res.returncode}): {_first_nonempty_line(res.combined)}",
                res,
            )

        return run

    for consent_label, args_fn, env_ov in (
        (
            "split_backend_help_skips_eula_preflight",
            lambda sb: ["--backend", "--work-dir", os.path.join(sb.work, "be"), "--help"],
            None,
        ),
        (
            "split_proxy_help_skips_eula_preflight",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml"), "--help"],
            None,
        ),
        (
            "split_backend_accept_eula_bypasses_preflight",
            lambda sb: ["--backend", "--work-dir", os.path.join(sb.work, "be"), "--accept-eula"],
            None,
        ),
        (
            "split_proxy_accept_eula_bypasses_preflight",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml"), "--accept-eula", "--check-config"],
            None,
        ),
        (
            "split_proxy_env_accept_eula_bypasses_preflight",
            lambda sb: ["--proxy", "--config", os.path.join(sb.work, "px", "proxy.toml"), "--check-config"],
            {"BEICHEN_ACCEPT_EULA": "1"},
        ),
    ):
        cases.append(_case_eula_preflight_passed(consent_label, args_fn, env_ov))

    # 6a2. D5-SUP-POLICY-01: Reject enabling backend auto-restart in standalone mode.
    cases.append(
        _case_reject(
            "supervision_policy_rejects_respawn_env",
            "supervision-policy",
            _standalone_base,
            re.compile(r"(?i)(?:auto[- ]restart|respawn|BEICHEN_GATE_BACKEND_RESPAWN)"),
            "BEICHEN_GATE_BACKEND_RESPAWN=1 rejected",
            env_overrides={"BEICHEN_GATE_BACKEND_RESPAWN": "1"},
        )
    )

    # 6b. Preexisting unsafe forwarding-secret modes fail closed without repair.
    permissive_secret = b"0123456789abcdef0123456789abcdef\n"
    cases.append(
        _case_reject(
            "secret_permissive_mode_0644_check_config_rejected_no_mutation",
            "secret-policy",
            lambda sb: _standalone_base(sb) + ["--accept-eula"],
            re.compile(
                r"(?i)(?:forwarding secret|secret).*(?:owner-only|0600|permissive|mode|permission)"
                r"|(?:owner-only|0600|permissive|mode|permission).*(?:forwarding secret|secret)"
            ),
            "permissive forwarding secret mode",
            seed_files={"forwarding.secret": permissive_secret},
            require_exact_files={"forwarding.secret": permissive_secret},
        )
    )

    # 7. Operator-provided raw backend args preserved where possible (no build executed).
    cases.append(
        _case_raw_backend_args_preserved(
            "raw_backend_args_space_form_accepted",
            [
                "--view-distance", "6",
                "--simulation-distance", "8",
                "--motd", "Operator Sandbox 26.4",
                "--seed", "424242",
                "--max-players", "32",
            ],
            check_extra_words=True,
        )
    )
    cases.append(
        _case_raw_backend_args_preserved(
            "raw_backend_args_inline_form_accepted",
            [
                "--view-distance=6",
                "--worldgen=vanilla",
                "--difficulty=normal",
                "--gamemode=survival",
                "--pvp=true",
                "--compression=256",
                "--max-ticks=10",
            ],
        )
    )
    cases.append(
        _case_raw_backend_args_preserved(
            "raw_backend_args_quoted_motd_spaces_preserved",
            ["--motd", "Hello World - Day 1 (Survival)"],
            check_extra_words=True,
        )
    )
    cases.append(
        _case_raw_backend_args_preserved(
            "raw_backend_args_no_shell_eval",
            ["--motd", "safe $(touch __M1__); touch __M2__"],
            forbidden_marker_rel="inj_marker",
        )
    )

    return cases


def run_self_test(launcher_path: str, *, timeout: float, verbose: bool) -> int:
    launcher_abs = os.path.abspath(launcher_path)
    if not os.path.isfile(launcher_abs):
        print(f"error: --launcher file not found: {launcher_abs}", file=sys.stderr)
        return 2
    if not os.access(launcher_abs, os.R_OK):
        print(f"error: --launcher file not readable: {launcher_abs}", file=sys.stderr)
        return 2
    if not os.access(launcher_abs, os.X_OK):
        print(f"note: launcher is not executable; invoking via bash: {launcher_abs}")

    cases = build_cases()
    results: list[CaseResult] = []
    print(f"=== Standalone Role Launcher Self-Test ({len(cases)} cases) ===")
    print(f"launcher: {launcher_abs}")

    for fn in cases:
        try:
            cr = fn(launcher_abs, timeout)
        except Exception as exc:  # pragma: no cover - defensive runner guard
            cr = CaseResult(getattr(fn, "__name__", "unknown"), "runner", False, f"runner exception: {exc}")
        results.append(cr)
        tag = "PASS" if cr.passed else "FAIL"
        print(f"[{tag}] {cr.group}/{cr.name}: {cr.detail}")
        if (not cr.passed or verbose) and cr.result is not None:
            print(f"  cmd: {list(cr.result.cmd)}")
            if cr.result.env_overrides:
                print(f"  env: {cr.result.env_overrides}")
            print(f"  rc={cr.result.returncode} timed_out={cr.result.timed_out}")
            print(f"  stdout: {_excerpt(cr.result.stdout)}")
            print(f"  stderr: {_excerpt(cr.result.stderr)}")

    passed = sum(1 for r in results if r.passed)
    failed = len(results) - passed
    print(f"SUMMARY: {passed}/{len(results)} passed, {failed} failed")
    return 0 if failed == 0 else 1


def main(argv: Optional[list[str]] = None) -> int:
    default_launcher = os.path.join(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
        "deploy",
        "release",
        "beichenmc",
    )
    parser = argparse.ArgumentParser(
        description="Independent stdlib-only CLI robustness & role-conflict tests for the BeichenMC launcher.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run the offline CLI robustness and role-conflict test suite against --launcher PATH.",
    )
    parser.add_argument(
        "--launcher",
        default=default_launcher,
        metavar="PATH",
        help="Path to the launcher script to test (default: deploy/release/beichenmc).",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=DEFAULT_TIMEOUT_S,
        help=f"Per-case timeout in seconds (default: {DEFAULT_TIMEOUT_S}, max: {MAX_TIMEOUT_S}).",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="Print command and output excerpts for passing cases as well as failures.",
    )
    args = parser.parse_args(argv)

    if not args.self_test:
        parser.print_help(sys.stderr)
        print("error: pass --self-test to run the standalone role CLI suite", file=sys.stderr)
        return 2
    if args.timeout <= 0.0 or args.timeout > MAX_TIMEOUT_S:
        print(f"error: --timeout must be in (0, {MAX_TIMEOUT_S}]", file=sys.stderr)
        return 2

    return run_self_test(args.launcher, timeout=args.timeout, verbose=args.verbose)


if __name__ == "__main__":
    raise SystemExit(main())
