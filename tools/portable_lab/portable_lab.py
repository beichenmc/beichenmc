#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Strict portable Linux profile probe, verifier, and classifier for BeichenMC.

Subcommands:
  probe-openssl [--arch ARCH] [--openssl-prefix DIR] [--require-dev] [--json-out PATH]
      Discover a real system/prefix OpenSSL 3 installation (headers, .so.3
      SONAMEs, and presence of static .a archives). Fails loudly if missing.
      Never creates fake libraries or copies dependencies.

  verify --bundle DIR [options]
      Verify an extracted Linux release bundle under two explicit profiles:
        - shared-openssl3: generic ISA baseline, max-glibc <= 2.38 on all apps
          and plugins, real system OpenSSL 3 SONAME linkage (libssl.so.3,
          libcrypto.so.3) on xbeichen/xbeichen_proxy only, zero unexpected
          DT_NEEDED, zero copied .so deps, zero RPATH/private leaks, Geyser
          policy intact, plugin_guard.sh pass, and unmodified blood-dev
          release-check with strict fail-closed classification of any
          /users/profiles/minecraft/ or shared-OpenSSL-3 finding.
        - strict: additionally requires blood-dev release-check --strict to
          exit 0 natively and zero dynamic OpenSSL 3 DT_NEEDED entries, so real
          strict self-contained blockers are faithfully exposed as HOLD (exit 10).

  self-test
      Run stdlib unit tests covering parsers, glibc checks, DT_NEEDED policy,
      /users/profiles/minecraft/ strict classification, blood-dev finding
      classification, and Geyser policy checks (no Blood or native binary exec).

Exit codes:
  0   Requested profile(s) passed natively with zero strict blockers.
  1   Real verification failure or missing prerequisite/tool.
  2   Invalid CLI usage.
  10  shared-openssl3 checks passed, but strict profile is HOLD due to
      explicitly reported real strict blockers (no errors suppressed).
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
from typing import Any, Optional
import unittest

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_REPO_ROOT = SCRIPT_DIR.parents[1]

# Ensure local portable_lab helpers resolve regardless of caller cwd/sys.path.
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
import elf_policy  # type: ignore[import-not-found]  # noqa: E402
from elf_policy import (  # type: ignore[import-not-found]  # noqa: E402
    detect_relr_issues,
    match_026_header_line,
    match_026_ok_line,
    parse_dynamic_text,
    parse_ldd_output,
    parse_sections_for_relr,
    parse_verneed_text,
    validate_aarch64_sysroot,
)

# Reuse canonical repo allowlists from tools/test_release_archive.py without duplicating them.
sys.path.insert(0, str(DEFAULT_REPO_ROOT / "tools"))
try:
    import test_release_archive as repo_archive  # type: ignore[import-not-found]
except ImportError as exc:  # pragma: no cover - surfaced clearly at runtime
    sys.stderr.write(f"FAIL: unable to import tools/test_release_archive.py: {exc}\n")
    sys.exit(1)

REQUIRED_APPS = ("xbeichen", "xbeichen_proxy", "xb_pregen")
OPENSSL_LINKED_APPS = frozenset({"xbeichen", "xbeichen_proxy"})
PURE_BLOOD_APPS = frozenset({"xb_pregen"})

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_USAGE = 2
EXIT_STRICT_HOLD = 10

ELF_MACHINES: dict[str, int] = {
    "linux-x86_64": 62,
    "linux-arm64": 183,
}
MULTIARCH_DIRS: dict[str, tuple[str, ...]] = {
    "linux-x86_64": ("x86_64-linux-gnu",),
    "linux-arm64": ("aarch64-linux-gnu",),
}
BLOOD_DEV_TARGETS: dict[str, str] = {
    "linux-x86_64": "linux-x86_64-baseline",
    "linux-arm64": "linux-arm64",
}

ALLOWED_LOADER_RE = re.compile(
    r"^(?:ld-linux-x86-64\.so\.2|ld-linux-aarch64\.so\.1|ld-linux\.so\.\d+)$"
)
ALLOWED_BASE_NEEDED_RE = re.compile(
    r"^(?:libc\.so\.6|libm\.so\.6|libpthread\.so\.0|libdl\.so\.2|librt\.so\.1|"
    r"libgcc_s\.so\.1|libresolv\.so\.2|libutil\.so\.1|"
    r"ld-linux-x86-64\.so\.2|ld-linux-aarch64\.so\.1|ld-linux\.so\.\d+)$"
)
REQUIRED_OPENSSL3_SONAMES = ("libssl.so.3", "libcrypto.so.3")
ALLOWED_OPENSSL3_NEEDED = frozenset(REQUIRED_OPENSSL3_SONAMES)

# Exact runtime dlopen() SONAMEs present in pkg/xb_ossl/c_shim/ (informational only;
# must NOT appear in DT_NEEDED for the default build).
OPTIONAL_AUTH_DLOPEN_SONAMES = (
    ("libcrypt.so.1", "pkg/xb_ossl/c_shim/xb_login_password.inc:148"),
    ("libargon2.so.1", "pkg/xb_ossl/c_shim/xb_login_password.inc:175"),
    ("libmariadb.so.3", "pkg/xb_ossl/c_shim/xb_login_db.inc:189"),
)

# Exact Mojang API strings in this repo (never generalized to /users/).
MOJANG_PROFILE_URL_SOURCE = "pkg/xb_proxy_core/login_config.blood:11"
MOJANG_PROFILE_PATH_SOURCE = "pkg/xb_proxy_core/login.blood:66"
ALLOWED_MOJANG_USERS_PREFIX = "/users/profiles/minecraft"
# Strictly lowercase Mojang API path only (optional api.mojang.com prefix).
# Never permits traversal (..), backslashes, or arbitrary /users/<other> paths.
MOJANG_USERS_TOKEN_RE = re.compile(
    r"(?:https://api\.mojang\.com|api\.mojang\.com)?"
    r"/users/profiles/minecraft(?:/(?:[A-Za-z0-9_]{1,16}|\$name|%s|\{\})?)?"
    r"(?![A-Za-z0-9_./\\-])"
)
ANY_USERS_CI_RE = re.compile(r"/users/", re.IGNORECASE)

# Build/private path scanner patterns (constructed cleanly like test_release_archive.py).
PRIVATE_PATH_PATTERNS: tuple[str, ...] = (
    "".join(["/ho", "me/"]),
    "".join(["/Us", "ers/"]),
    "".join(["/ro", "ot/"]),
    "".join(["C:", "\\Us", "ers\\"]),
    "".join(["/mn", "t/e/"]),
    "".join(["/mn", "t/c/"]),
)

FORBIDDEN_NEEDED_RE = re.compile(
    r"(?:libjvm|libpython|libbedrock|libgeyser|libmariadb|libcrypt\.so|libargon2|"
    r"libstdc\+\+|libssl\.so\.1|libcrypto\.so\.1)",
    re.IGNORECASE,
)
BEDROCK_SYMBOL_RE = re.compile(
    r"xb_geyser|xb_bedrock_(?:proto|raknet|nethernet)", re.IGNORECASE
)
BEDROCK_STRING_RE = re.compile(
    r"xb_geyser[._:/]|xb_bedrock_(?:proto|raknet|nethernet)|bedrock/mappings\.bin\.zlib"
)

READELF_NEEDED_RE = elf_policy.READELF_NEEDED_RE
READELF_SONAME_RE = elf_policy.READELF_SONAME_RE
READELF_RPATH_RE = elf_policy.READELF_RPATH_RE
READELF_RUNPATH_RE = elf_policy.READELF_RUNPATH_RE
READELF_VERNEED_NAME_RE = elf_policy.READELF_VERNEED_NAME_RE
GLIBC_VER_RE = elf_policy.GLIBC_VER_RE
OPENSSL_VER_RE = elf_policy.OPENSSL_VER_RE
LDD_ARROW_RE = elf_policy.LDD_ARROW_RE
LDD_DIRECT_RE = elf_policy.LDD_DIRECT_RE
MAX_GLIBC_RE = elf_policy.MAX_GLIBC_RE

# Conservative keywords indicating a blood-dev output line carries a finding/error.
BLOOD_DEV_FINDING_LINE_RE = re.compile(
    r"(?:\b(?:fail|failed|failure|error|err|warn|warning|reject|rejected|block|blocked|"
    r"violation|leak|leaked|unsupported|forbidden|non-portable|missing|exceeds|unexpected|"
    r"denied|unsafe|disallow|disallowed|invalid|cannot|glibc_\d|dt_needed|needed|"
    r"rpath|runpath|libssl|libcrypto|libjvm|libpython|libstdc\+\+|bedrock|geyser|eula|"
    r"avx|sse|bmi|fma|neon|dotprod|sve|secret|token)\b|"
    r"/home/|/users/|/root/|/mnt/|c:\\users\\)",
    re.IGNORECASE,
)
BLOOD_DEV_NON_USERS_BLOCKER_RE = re.compile(
    r"(?:\b(?:glibc|symbol|needed|dt_needed|rpath|runpath|isa|avx|sse|bmi|fma|neon|"
    r"dotprod|sve|openssl|libssl|libcrypto|libjvm|libpython|libmariadb|libcrypt|"
    r"libargon2|libstdc\+\+|bedrock|geyser|eula|secret|token|email|private key|"
    r"license|copyleft|symlink|elf|machine|e_machine|checksum|sha256)\b|"
    r"/home/|/root/|/mnt/|c:\\users\\)",
    re.IGNORECASE,
)
BLOOD_DEV_NON_OSSL_LIB_RE = re.compile(
    r"\b(?:libjvm|libpython|libbedrock|libgeyser|libmariadb|libcrypt\.so|libargon2|"
    r"libstdc\+\+|libssl\.so\.(?!3\b)\d|libcrypto\.so\.(?!3\b)\d|"
    r"lib[a-z0-9_+-]+\.so(?:\.\d+)*)\b",
    re.IGNORECASE,
)
BLOOD_DEV_OSSL_SONAME_RE = re.compile(r"\b(?:libssl|libcrypto)\.so\.3\b")
BLOOD_DEV_SUMMARY_FOOTER_RE = re.compile(
    r"^(?:(?:blood-dev\s+)?release-check\s*[:\-]\s*)?"
    r"(?:failed|fail|error|errors|summary)\b"
    r"[^/\\]*\(\s*\d+\s+(?:error|errors|issue|issues|finding|findings|failure|failures|blocker|blockers)"
    r"(?:\s*,\s*\d+\s+(?:warning|warnings|error|errors|issue|issues|finding|findings|failure|failures|blocker|blockers))*\s*\)\.?\s*$"
    r"|^(?:total|summary)\s*:\s*\d+\s+(?:error|errors|issue|issues|finding|findings|failure|failures|blocker|blockers)"
    r"(?:\s*,\s*\d+\s+(?:warning|warnings|error|errors|issue|issues|finding|findings|failure|failures|blocker|blockers))*\s*\.?$",
    re.IGNORECASE,
)
BLOOD_DEV_FOOTER_FORBIDDEN_RE = re.compile(
    r"(?:\bglibc\b|\bverneed\b|\bneeded\b|\bdt_needed\b|\brpath\b|\brunpath\b|"
    r"\bisa\b|\bavx\b|\bsse\b|\bbmi\b|\bfma\b|\bneon\b|\bdotprod\b|\bsve\b|"
    r"\bsymbol\b|\bbedrock\b|\bgeyser\b|\beula\b|\blicense\b|\bcopyleft\b|"
    r"\bsecret\b|\btoken\b|\bemail\b|\bsymlink\b|\bsha256\b|\bchecksum\b|"
    r"\belf\b|\bmachine\b|\busers\b|\bopenssl\b|\blib[a-z0-9_+-]*\.so\b)",
    re.IGNORECASE,
)
# Observed 0.0.26 blood-dev release-check structured output patterns (strictly anchored).
BLOOD_DEV_026_STRUCTURED_LINE_RE = re.compile(
    r"^(?:ok|FAIL|SKIP|WARN|ERROR)\s+\S+\s+\[[A-Za-z0-9_.:-]+\]\s+.+$",
    re.IGNORECASE,
)
BLOOD_DEV_026_OK_STRINGS_RE = elf_policy.BLOOD_DEV_026_OK_STRINGS_RE
BLOOD_DEV_026_OK_DOCS_RE = elf_policy.BLOOD_DEV_026_OK_DOCS_RE
BLOOD_DEV_026_OK_TOOLING_RE = elf_policy.BLOOD_DEV_026_OK_TOOLING_RE
BLOOD_DEV_026_OK_ISA_RE = elf_policy.BLOOD_DEV_026_OK_ISA_RE
BLOOD_DEV_026_OK_DEPS_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[deps\]\s+(?P<count>[1-9]\d*)\s+"
    r"DT_NEEDED entr\(y/ies\) are the C runtime, libm/libdl/libpthread/librt or libgcc_s$",
    re.ASCII,
)
BLOOD_DEV_026_STRUCTURED_OK_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[(?P<tag>[A-Za-z0-9_.:-]+)\]\s+.+$",
    re.IGNORECASE,
)
BLOOD_DEV_OK_PREFIX_RE = re.compile(r"^ok\b", re.IGNORECASE)
BLOOD_DEV_NON_OK_STATUS_RE = re.compile(
    r"^(?:skip|skipped|warn|warning|error|err|fail|failed)\b",
    re.IGNORECASE,
)
BLOOD_DEV_OK_REJECT_RE = re.compile(
    r"(?:\b(?:skip|skipped|skipping|partial|partially|incomplete|truncat(?:e|ed|ing)|"
    r"unscanned|not\s+checked|not\s+verified|unverified|not\s+run|omitted|deferred|"
    r"bypass|bypassed|bypassing|ignor(?:e|ed|ing)|"
    r"fail|failed|failing|failure|error|errors|err|warn|warning|warnings|warned)\b|"
    r"\b0+\s+(?:decoded|(?:libs?|files?|items?|checks?|entries?|symbols?)\s+(?:decoded|scanned|checked))\b)",
    re.IGNORECASE,
)
BLOOD_DEV_026_FAIL_FOOTER_RE = re.compile(
    r"^blood-dev\s+release-check:\s+FAILED:\s+(?P<failing>\d+)\s+failing\s+check\(s\),\s+"
    r"(?P<skipped>\d+)\s+skipped;\s+do\s+not\s+upload$"
)
BLOOD_DEV_026_ASSET_PASS_FOOTER_RE = re.compile(
    r"^blood-dev\s+release-check:\s+ok:\s+(?P<assets>\d+)\s+asset\(s\),\s+"
    r"(?P<skipped>\d+)\s+check\(s\)\s+skipped$",
    re.ASCII,
)
BLOOD_DEV_026_PASS_FOOTER_RE = re.compile(
    r"^blood-dev\s+release-check:\s+(?:ok|OK|pass|PASS|passed|PASSED)"
    r"(?::\s*(?P<body_colon>.+)|\s+\((?P<body_paren>.+)\))$"
)
BLOOD_DEV_ZERO_FOOTER_TOKEN_RE = re.compile(
    r"\b0\s+(?:failing(?:\s+check\(s\))?|error(?:\(s\)|s)?|failure(?:\(s\)|s)?|"
    r"warning(?:\(s\)|s)?|issue(?:\(s\)|s)?|finding(?:\(s\)|s)?|blocker(?:\(s\)|s)?|"
    r"skipped)(?![A-Za-z0-9_])",
    re.IGNORECASE,
)
BLOOD_DEV_FOOTER_SEPARATORS_RE = re.compile(r"^[\s,;:.]*$")
BLOOD_DEV_RELEASE_CHECK_FOOTER_PREFIX_RE = re.compile(
    r"^(?:blood-dev\s+)?release-check\s*[:\-]\s*(?P<rest>.*)$",
    re.IGNORECASE,
)
BLOOD_DEV_LEGACY_FOOTER_PAIR_RE = re.compile(
    r"(?P<num>\d+)\s+(?P<kind>error|errors|issue|issues|finding|findings|failure|failures|"
    r"blocker|blockers|warning|warnings|skipped)\b",
    re.IGNORECASE,
)
BLOOD_DEV_026_USERS_P_LEAK_RE = re.compile(
    r"^FAIL\s+(?P<art>\S+)\s+\[leak\]\s+a private reference in (?P<art2>\S+)'s strings: /users/p$"
)
BLOOD_DEV_026_STRUCTURED_FAIL_RE = re.compile(
    r"^FAIL\s+(?P<art>\S+)\s+\[(?P<tag>[A-Za-z0-9_.:-]+)\]\s+(?P<body>.+)$"
)
BLOOD_DEV_026_STRINGS_REF_ART_RE = re.compile(r"\bin (?P<art2>\S+)'s strings:")
BLOOD_DEV_026_OSSL_DEPS_FAIL_RE = re.compile(
    r"^FAIL\s+(?P<art>\S+)\s+\[deps\]\s+DT_NEEDED names (?P<soname>(?:libssl|libcrypto)\.so\.3), "
    r"which is not a system library a portable asset may need$"
)
BLOOD_DEV_LEGACY_OSSL_FAIL_RE = re.compile(
    r"^FAIL:\s+(?:(?P<art>\S+):\s+)?dynamic library not portable:\s+"
    r"(?P<soname>(?:libssl|libcrypto)\.so\.3)$",
    re.IGNORECASE,
)
BLOOD_DEV_LEGACY_PREFIX_ART_RE = re.compile(r"^FAIL:\s+(?P<art>\S+):\s+", re.IGNORECASE)

WIN_USERS_PRIVATE_PAT = "".join(["C:", "\\Us", "ers\\"])
WIN_USERS_CI_RE = re.compile(re.escape(WIN_USERS_PRIVATE_PAT), re.IGNORECASE)
RAW_WIN_USERS_CI_RE = re.compile(re.escape(WIN_USERS_PRIVATE_PAT.encode("ascii")), re.IGNORECASE)
RAW_WIN_USERS_UTF16LE_CI_RE = re.compile(
    rb"[cC]\x00:\x00\\\x00[uU]\x00[sS]\x00[eE]\x00[rR]\x00[sS]\x00\\\x00"
)
RAW_WIN_USERS_UTF16BE_CI_RE = re.compile(
    rb"\x00[cC]\x00:\x00\\\x00[uU]\x00[sS]\x00[eE]\x00[rR]\x00[sS]\x00\\"
)
RAW_USERS_CI_RE = re.compile(rb"/users/", re.IGNORECASE)
RAW_USERS_UTF16LE_CI_RE = re.compile(
    rb"/\x00[uU]\x00[sS]\x00[eE]\x00[rR]\x00[sS]\x00/\x00"
)
RAW_USERS_UTF16BE_CI_RE = re.compile(
    rb"\x00/\x00[uU]\x00[sS]\x00[eE]\x00[rR]\x00[sS]\x00/"
)

STATIC_OPENSSL3_BANNER_RE = re.compile(r"\bOpenSSL\s+3\.\d+\.\d+(?:[-+][A-Za-z0-9._-]+)?\b")
STATIC_OPENSSL3_REQUIRED_SYMS = ("SSL_CTX_new", "EVP_DigestInit_ex")


def canonical_arch(raw: Optional[str] = None) -> str:
    if raw is None:
        raw = os.uname().machine
        mapping = {
            "x86_64": "linux-x86_64",
            "amd64": "linux-x86_64",
            "aarch64": "linux-arm64",
            "arm64": "linux-arm64",
        }
        if raw not in mapping:
            raise ValueError(f"unsupported host architecture: {raw}")
        return mapping[raw]
    norm = raw.strip().lower()
    if norm in ("linux-x86_64", "linux-amd64", "x86_64", "amd64"):
        return "linux-x86_64"
    if norm in ("linux-arm64", "linux-aarch64", "arm64", "aarch64"):
        return "linux-arm64"
    raise ValueError(f"unsupported --arch {raw!r} (expected linux-x86_64 or linux-arm64)")


def parse_max_glibc(raw: str) -> tuple[int, int]:
    m = MAX_GLIBC_RE.match(raw.strip())
    if not m:
        raise ValueError(f"invalid --max-glibc {raw!r} (expected MAJOR.MINOR, e.g. 2.38)")
    return int(m.group(1)), int(m.group(2))


def run_cmd(
    argv: list[str],
    *,
    cwd: Optional[Path] = None,
    env: Optional[dict[str, str]] = None,
    timeout: int = 120,
) -> subprocess.CompletedProcess[str]:
    merged_env = dict(os.environ if env is None else env)
    merged_env["LC_ALL"] = "C"
    merged_env["LANG"] = "C"
    return subprocess.run(
        argv,
        cwd=str(cwd) if cwd else None,
        env=merged_env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        errors="replace",
        timeout=timeout,
        check=False,
    )


def require_tool(name: str) -> str:
    resolved = shutil.which(name)
    if not resolved:
        raise RuntimeError(f"required tool not found on PATH: {name}")
    return resolved


def parse_elf_header_bytes(path: Path) -> tuple[int, int, int]:
    with path.open("rb") as fh:
        hdr = fh.read(20)
    if len(hdr) < 20 or hdr[:4] != b"\x7fELF":
        raise ValueError(f"{path}: not a valid ELF binary")
    ei_class = hdr[4]
    ei_data = hdr[5]
    if ei_class != 2 or ei_data != 1:
        raise ValueError(f"{path}: expected ELF64 LE (class=2, data=1), got ({ei_class}, {ei_data})")
    e_machine = struct.unpack_from("<H", hdr, 18)[0]
    return ei_class, ei_data, e_machine


def read_elf_dynamic(path: Path) -> dict[str, list[str]]:
    readelf = require_tool("readelf")
    proc = run_cmd([readelf, "-d", "-W", "--", str(path)])
    if proc.returncode != 0:
        raise RuntimeError(f"readelf -d -W failed on {path}: {proc.stderr.strip()}")
    return parse_dynamic_text(proc.stdout)


def read_elf_relr_sections(path: Path) -> list[str]:
    readelf = require_tool("readelf")
    proc = run_cmd([readelf, "-S", "-W", "--", str(path)])
    if proc.returncode != 0:
        raise RuntimeError(f"readelf -S -W failed on {path}: {proc.stderr.strip()}")
    return parse_sections_for_relr(proc.stdout)


def read_elf_verneed(path: Path) -> dict[str, Any]:
    readelf = require_tool("readelf")
    proc = run_cmd([readelf, "--version-info", "--", str(path)])
    if proc.returncode != 0:
        raise RuntimeError(f"readelf --version-info failed on {path}: {proc.stderr.strip()}")
    return parse_verneed_text(proc.stdout)


def _parse_openssl_version_header(header: Path) -> tuple[bool, Optional[str]]:
    if not header.is_file():
        return False, None
    text = header.read_text(encoding="utf-8", errors="replace")
    m_major = re.search(r"^\s*#\s*define\s+OPENSSL_VERSION_MAJOR\s+(\d+)\b", text, re.M)
    m_str = re.search(r'^\s*#\s*define\s+OPENSSL_VERSION_STR\s+"([^"]+)"', text, re.M)
    ver_str = m_str.group(1) if m_str else None
    if m_major and int(m_major.group(1)) == 3:
        return True, ver_str or "3.x"
    if ver_str and ver_str.startswith("3."):
        return True, ver_str
    return False, ver_str


def _verify_shared_lib(path: Path, expected_soname: str, expected_machine: int) -> tuple[bool, str]:
    if not path.exists():
        return False, f"missing: {path}"
    resolved = path.resolve(strict=False)
    if not resolved.is_file() or resolved.stat().st_size <= 0:
        return False, f"not a regular nonempty file: {path} -> {resolved}"
    try:
        _, _, e_machine = parse_elf_header_bytes(resolved)
    except Exception as exc:
        return False, str(exc)
    if e_machine != expected_machine:
        return False, f"ELF e_machine mismatch for {resolved}: expected {expected_machine}, got {e_machine}"
    try:
        dyn = read_elf_dynamic(resolved)
    except Exception as exc:
        return False, str(exc)
    if expected_soname not in dyn["soname"]:
        return False, f"DT_SONAME mismatch for {resolved}: expected {expected_soname}, got {dyn['soname']}"
    return True, str(resolved)


def probe_openssl3(
    *,
    arch: str,
    prefix: Optional[str] = None,
    require_dev: bool = False,
) -> dict[str, Any]:
    expected_machine = ELF_MACHINES[arch]
    multiarch = MULTIARCH_DIRS[arch]
    issues: list[str] = []
    source = "none"
    include_dir: Optional[Path] = None
    lib_dirs: list[Path] = []
    version_str: Optional[str] = None
    pkg_config_ver: Optional[str] = None

    effective_prefix = prefix or os.environ.get("OPENSSL_ROOT_DIR") or os.environ.get("OPENSSL_DIR")
    if effective_prefix:
        p = Path(effective_prefix).expanduser().resolve()
        if not p.is_dir():
            return {
                "ok": False,
                "arch": arch,
                "source": "explicit-prefix",
                "prefix": str(p),
                "issues": [f"OpenSSL 3 prefix directory not found: {p}"],
            }
        source = "explicit-prefix"
        inc = p / "include"
        if inc.is_dir():
            include_dir = inc
        for sub in (p / "lib64", p / "lib", *(p / "lib" / ma for ma in multiarch)):
            if sub.is_dir() and sub not in lib_dirs:
                lib_dirs.append(sub)
    else:
        pkg_cfg = shutil.which("pkg-config")
        if pkg_cfg:
            p_ver = run_cmd([pkg_cfg, "--modversion", "openssl"])
            if p_ver.returncode == 0 and p_ver.stdout.strip():
                source = "pkg-config"
                pkg_config_ver = p_ver.stdout.strip()
                p_cflags = run_cmd([pkg_cfg, "--variable=includedir", "openssl"])
                if p_cflags.returncode == 0 and p_cflags.stdout.strip():
                    cand_inc = Path(p_cflags.stdout.strip())
                    if cand_inc.is_dir():
                        include_dir = cand_inc
                p_libdir = run_cmd([pkg_cfg, "--variable=libdir", "openssl"])
                if p_libdir.returncode == 0 and p_libdir.stdout.strip():
                    cand_lib = Path(p_libdir.stdout.strip())
                    if cand_lib.is_dir():
                        lib_dirs.append(cand_lib)
        if include_dir is None:
            for cand_inc in (Path("/usr/include"), Path("/usr/local/include")):
                if (cand_inc / "openssl" / "opensslv.h").is_file():
                    include_dir = cand_inc
                    if source == "none":
                        source = "system-default"
                    break
        for base in (Path("/usr/lib"), Path("/lib"), Path("/usr/local/lib")):
            for cand in (base, *(base / ma for ma in multiarch)):
                if cand.is_dir() and cand not in lib_dirs:
                    lib_dirs.append(cand)
        if Path("/usr/lib64").is_dir() and Path("/usr/lib64") not in lib_dirs:
            lib_dirs.append(Path("/usr/lib64"))

    dev_headers_ok = False
    headers_checked: dict[str, bool] = {}
    if include_dir is not None:
        ver_hdr = include_dir / "openssl" / "opensslv.h"
        is_v3, version_str = _parse_openssl_version_header(ver_hdr)
        headers_checked = {
            "openssl/opensslv.h": ver_hdr.is_file(),
            "openssl/ssl.h": (include_dir / "openssl" / "ssl.h").is_file(),
            "openssl/evp.h": (include_dir / "openssl" / "evp.h").is_file(),
        }
        dev_headers_ok = is_v3 and all(headers_checked.values())
        if not is_v3 and headers_checked["openssl/opensslv.h"]:
            issues.append(f"OpenSSL header is not version 3.x (found {version_str!r} in {ver_hdr})")
        elif require_dev and not dev_headers_ok:
            missing_hdrs = [k for k, ok in headers_checked.items() if not ok]
            issues.append(f"missing OpenSSL 3 development headers under {include_dir}: {missing_hdrs}")
    elif require_dev:
        issues.append("OpenSSL 3 development headers not found (install libssl-dev or pass --openssl-prefix)")

    if pkg_config_ver is not None and not pkg_config_ver.startswith("3."):
        issues.append(f"pkg-config openssl is not version 3.x (found {pkg_config_ver!r})")

    shared_libs: dict[str, dict[str, Any]] = {}
    for soname in REQUIRED_OPENSSL3_SONAMES:
        found: Optional[dict[str, Any]] = None
        last_err = "not found in searched library directories"
        for ld in lib_dirs:
            cand = ld / soname
            if not cand.exists():
                continue
            ok, detail = _verify_shared_lib(cand, soname, expected_machine)
            if ok:
                found = {"ok": True, "path": str(cand), "resolved": detail}
                break
            last_err = detail
        if found is None:
            shared_libs[soname] = {"ok": False, "error": last_err}
            issues.append(f"real OpenSSL 3 runtime library {soname} unavailable: {last_err}")
        else:
            shared_libs[soname] = found

    dev_symlinks: dict[str, Optional[str]] = {}
    static_libs: dict[str, Optional[dict[str, Any]]] = {}
    for base_name in ("libssl", "libcrypto"):
        link_path: Optional[str] = None
        arch_info: Optional[dict[str, Any]] = None
        for ld in lib_dirs:
            so_link = ld / f"{base_name}.so"
            if link_path is None and so_link.exists():
                link_path = str(so_link)
            a_file = ld / f"{base_name}.a"
            if arch_info is None and a_file.is_file() and a_file.stat().st_size > 0:
                arch_info = {"path": str(a_file), "size_bytes": a_file.stat().st_size}
        dev_symlinks[f"{base_name}.so"] = link_path
        static_libs[f"{base_name}.a"] = arch_info
        if require_dev and link_path is None:
            issues.append(f"missing OpenSSL 3 link library {base_name}.so (install libssl-dev or pass --openssl-prefix)")

    pkg_config_dir: Optional[str] = None
    for ld in lib_dirs:
        pc = ld / "pkgconfig"
        if (pc / "openssl.pc").is_file():
            pkg_config_dir = str(pc)
            break

    ok = not issues
    return {
        "ok": ok,
        "arch": arch,
        "source": source,
        "prefix": str(Path(effective_prefix).expanduser().resolve()) if effective_prefix else None,
        "include_dir": str(include_dir) if include_dir else None,
        "lib_dirs": [str(d) for d in lib_dirs],
        "pkg_config_dir": pkg_config_dir,
        "pkg_config_version": pkg_config_ver,
        "header_version": version_str,
        "headers": headers_checked,
        "dev_headers_ok": dev_headers_ok,
        "dev_symlinks": dev_symlinks,
        "shared_libs": shared_libs,
        "static_libs_present": static_libs,
        "issues": issues,
    }


def classify_users_occurrences_in_line(line: str) -> dict[str, Any]:
    """Fail-closed check for every case-insensitive /users/ occurrence in a string/line.

    Returns ok=True ONLY when every /users/ hit is strictly the lowercase Mojang
    API route /users/profiles/minecraft (with no traversal or private paths).
    """
    raw_hits = list(ANY_USERS_CI_RE.finditer(line))
    if not raw_hits:
        return {"has_users": False, "all_mojang_api": False, "unexpected": []}

    # Reject any known private-path pattern anywhere on the same line.
    for pat in PRIVATE_PATH_PATTERNS:
        if pat in line:
            return {"has_users": True, "all_mojang_api": False, "unexpected": [f"private-path:{pat}"]}

    # Track spans covered by strictly valid lowercase Mojang API literals.
    covered: list[tuple[int, int]] = []
    for m in MOJANG_USERS_TOKEN_RE.finditer(line):
        end = m.end()
        # Reject traversal or backslash immediately continuing the matched API URL/path.
        tail = line[end : end + 4]
        if ".." in tail or "\\" in tail:
            continue
        covered.append((m.start(), end))

    unexpected: list[str] = []
    for hit in raw_hits:
        hs, he = hit.start(), hit.end()
        token = line[hs:he]
        if token != "/users/":
            unexpected.append(f"non-lowercase:{line[max(0, hs - 12) : he + 24]}")
            continue
        if not any(cs <= hs and he <= ce for cs, ce in covered):
            unexpected.append(line[max(0, hs - 12) : he + 40])
    return {
        "has_users": True,
        "all_mojang_api": not unexpected,
        "unexpected": unexpected,
    }


def detect_static_openssl3_evidence(strings_text: str, nm_defined_text: str) -> dict[str, Any]:
    """Check real static OpenSSL 3 evidence inside an ELF binary (anti-stub guard).

    Accepts either an OpenSSL 3.x.y version banner string in `.rodata` (survives
    `strip --strip-unneeded`) or both `SSL_CTX_new` and `EVP_DigestInit_ex`
    defined in the binary's symbol table.
    """
    banners: list[str] = []
    for line in strings_text.splitlines():
        if STATIC_OPENSSL3_BANNER_RE.search(line):
            banners.append(line.strip()[:160])
            if len(banners) >= 5:
                break
    defined_syms: set[str] = set()
    for line in nm_defined_text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[-1] in STATIC_OPENSSL3_REQUIRED_SYMS:
            defined_syms.add(parts[-1])
    has_required_syms = all(sym in defined_syms for sym in STATIC_OPENSSL3_REQUIRED_SYMS)
    return {
        "detected": bool(banners) or has_required_syms,
        "version_strings": banners,
        "defined_symbols": sorted(defined_syms),
    }


def _dedup_nonempty_patterns(forbidden_local_paths: tuple[str, ...]) -> tuple[str, ...]:
    return tuple(dict.fromkeys(p for p in (*PRIVATE_PATH_PATTERNS, *forbidden_local_paths) if p))


def _match_private_path_in_line(line: str, private_patterns: tuple[str, ...]) -> Optional[str]:
    for pat in private_patterns:
        if pat in line:
            return pat
    if WIN_USERS_CI_RE.search(line):
        return WIN_USERS_PRIVATE_PAT
    return None


def _count_private_paths_in_raw_bytes(data: bytes, private_patterns: tuple[str, ...]) -> int:
    total = 0
    win_pat_lower = WIN_USERS_PRIVATE_PAT.lower()
    for pat in private_patterns:
        if pat.lower() == win_pat_lower:
            continue
        total += data.count(pat.encode("utf-8"))
        total += data.count(pat.encode("utf-16-le"))
        total += data.count(pat.encode("utf-16-be"))
    total += len(RAW_WIN_USERS_CI_RE.findall(data))
    total += len(RAW_WIN_USERS_UTF16LE_CI_RE.findall(data))
    total += len(RAW_WIN_USERS_UTF16BE_CI_RE.findall(data))
    return total


def _scan_strings_text(
    strings_text: str,
    *,
    forbidden_local_paths: tuple[str, ...],
) -> dict[str, Any]:
    bedrock_hits: list[str] = []
    private_path_hits: list[str] = []
    mojang_users_hits: list[str] = []
    unexpected_users_hits: list[str] = []
    bedrock_count = 0
    private_path_count = 0
    mojang_users_count = 0
    unexpected_users_count = 0
    private_patterns = _dedup_nonempty_patterns(forbidden_local_paths)

    for line in strings_text.splitlines():
        if BEDROCK_STRING_RE.search(line):
            bedrock_count += 1
            if len(bedrock_hits) < 10:
                bedrock_hits.append(line[:180])
        matched_pat = _match_private_path_in_line(line, private_patterns)
        if matched_pat is not None:
            private_path_count += 1
            if len(private_path_hits) < 10:
                private_path_hits.append(f"[{matched_pat}] {line[:160]}")
        # Always classify /users/ occurrences even if line also matched a private path
        # pattern (e.g., uppercase /Users/<name> must appear in unexpected_users_hits).
        u = classify_users_occurrences_in_line(line)
        if u["has_users"]:
            if u["all_mojang_api"]:
                mojang_users_count += 1
                if len(mojang_users_hits) < 10:
                    mojang_users_hits.append(line[:180])
            else:
                unexpected_users_count += 1
                if len(unexpected_users_hits) < 10:
                    unexpected_users_hits.append(line[:180])

    return {
        "bedrock_hits": bedrock_hits,
        "bedrock_count": bedrock_count,
        "private_path_hits": private_path_hits,
        "private_path_count": private_path_count,
        "mojang_users_hits": mojang_users_hits,
        "mojang_users_count": mojang_users_count,
        "unexpected_users_hits": unexpected_users_hits,
        "unexpected_users_count": unexpected_users_count,
    }


def build_binary_users_proof(
    raw_bytes: bytes,
    *,
    strings_text: str,
    forbidden_local_paths: tuple[str, ...] = (),
) -> dict[str, Any]:
    """Scan complete raw binary bytes and strings_text without caps or truncation.

    Returns a definitive proof dict that is True only when every ASCII /users/
    occurrence (case-insensitive) belongs to a strictly lowercase Mojang API
    route, zero UTF-16LE/BE /users/ sequences exist, and zero private/local
    path patterns occur in either raw bytes or strings_text.
    """
    scan_complete = isinstance(raw_bytes, (bytes, bytearray))
    strings_scanned = isinstance(strings_text, str)
    data = bytes(raw_bytes) if scan_complete else b""
    raw_bytes_scanned = len(data)
    private_patterns = _dedup_nonempty_patterns(forbidden_local_paths)

    raw_users_ci_count = 0
    raw_users_mojang_count = 0
    raw_users_unexpected_count = 0
    for m in RAW_USERS_CI_RE.finditer(data):
        raw_users_ci_count += 1
        start = m.start()
        end = m.end()
        while start > 0 and 0x20 <= data[start - 1] <= 0x7E:
            start -= 1
        while end < raw_bytes_scanned and 0x20 <= data[end] <= 0x7E:
            end += 1
        run = data[start:end].decode("ascii")
        u = classify_users_occurrences_in_line(run)
        if u["has_users"] and u["all_mojang_api"]:
            raw_users_mojang_count += 1
        else:
            raw_users_unexpected_count += 1

    raw_users_utf16_count = (
        len(RAW_USERS_UTF16LE_CI_RE.findall(data))
        + len(RAW_USERS_UTF16BE_CI_RE.findall(data))
    )

    raw_private_path_count = _count_private_paths_in_raw_bytes(data, private_patterns)

    strings_users_mojang_count = 0
    strings_users_unexpected_count = 0
    strings_private_path_count = 0
    if strings_scanned:
        for line in strings_text.splitlines():
            if _match_private_path_in_line(line, private_patterns) is not None:
                strings_private_path_count += 1
            u = classify_users_occurrences_in_line(line)
            if u["has_users"]:
                if u["all_mojang_api"]:
                    strings_users_mojang_count += 1
                else:
                    strings_users_unexpected_count += 1

    definitive_mojang_only = (
        scan_complete
        and raw_bytes_scanned > 0
        and strings_scanned
        and raw_users_ci_count >= 1
        and raw_users_mojang_count == raw_users_ci_count
        and raw_users_unexpected_count == 0
        and raw_users_utf16_count == 0
        and raw_private_path_count == 0
        and strings_users_mojang_count >= 1
        and strings_users_unexpected_count == 0
        and strings_private_path_count == 0
    )
    return {
        "scan_complete": scan_complete,
        "raw_bytes_scanned": raw_bytes_scanned,
        "raw_users_ci_count": raw_users_ci_count,
        "raw_users_mojang_count": raw_users_mojang_count,
        "raw_users_unexpected_count": raw_users_unexpected_count,
        "raw_users_utf16_count": raw_users_utf16_count,
        "raw_private_path_count": raw_private_path_count,
        "strings_scanned": strings_scanned,
        "strings_users_mojang_count": strings_users_mojang_count,
        "strings_users_unexpected_count": strings_users_unexpected_count,
        "strings_private_path_count": strings_private_path_count,
        "definitive_mojang_only": definitive_mojang_only,
    }


def _is_valid_binary_users_proof(proof: Any) -> bool:
    if not isinstance(proof, dict):
        return False
    int_fields = (
        "raw_bytes_scanned",
        "raw_users_ci_count",
        "raw_users_mojang_count",
        "raw_users_unexpected_count",
        "raw_users_utf16_count",
        "raw_private_path_count",
        "strings_users_mojang_count",
        "strings_users_unexpected_count",
        "strings_private_path_count",
    )
    for field in int_fields:
        val = proof.get(field)
        if type(val) is not int or val < 0:
            return False
    return (
        proof.get("scan_complete") is True
        and proof.get("strings_scanned") is True
        and proof.get("definitive_mojang_only") is True
        and proof["raw_bytes_scanned"] > 0
        and proof["raw_users_ci_count"] >= 1
        and proof["raw_users_mojang_count"] == proof["raw_users_ci_count"]
        and proof["raw_users_unexpected_count"] == 0
        and proof["raw_users_utf16_count"] == 0
        and proof["raw_private_path_count"] == 0
        and proof["strings_users_mojang_count"] >= 1
        and proof["strings_users_unexpected_count"] == 0
        and proof["strings_private_path_count"] == 0
    )


def _all_valid_mojang_hits(hits: list[str]) -> bool:
    if not hits:
        return False
    for hit in hits:
        if not isinstance(hit, str):
            return False
        u = classify_users_occurrences_in_line(hit)
        if not (u["has_users"] and u["all_mojang_api"]):
            return False
    return True


def scan_binary_strings(
    path: Path,
    *,
    forbidden_local_paths: tuple[str, ...],
) -> dict[str, Any]:
    strings_bin = require_tool("strings")
    proc = run_cmd([strings_bin, "--", str(path)])
    if proc.returncode != 0:
        raise RuntimeError(f"strings failed on {path}: {proc.stderr.strip()}")
    return _scan_strings_text(proc.stdout, forbidden_local_paths=forbidden_local_paths)


def _redact_target_bin_paths(line: str, target_bin_paths: tuple[str, ...]) -> str:
    redacted = line
    candidates = sorted(
        {p for p in target_bin_paths if p and len(p) > 4 and p != "/"},
        key=len,
        reverse=True,
    )
    for target in candidates:
        if target in redacted:
            pat = re.compile(r"(?:(?<=^)|(?<=[\s:\"'(\[=]))" + re.escape(target) + r"(?=$|[\s:\"'),\]])")
            redacted = pat.sub("<TARGET_BIN>", redacted)
    return redacted


def _allowed_artifact_labels(artifact_name: str) -> frozenset[str]:
    base = Path(artifact_name).name
    return frozenset(lbl for lbl in (artifact_name, base, "<TARGET_BIN>") if lbl)


def _match_026_ok_line(
    line: str,
    allowed_artifacts: frozenset[str],
    *,
    expected_target: Optional[str] = None,
    max_glibc_str: Optional[str] = None,
    aarch64_sysroot: Optional[str] = None,
) -> bool:
    return match_026_ok_line(
        line,
        allowed_artifacts,
        expected_target=expected_target,
        max_glibc_str=max_glibc_str,
        aarch64_sysroot=aarch64_sysroot,
    )


def _parse_footer_line(line: str, orig: str) -> Optional[dict[str, Any]]:
    m026 = BLOOD_DEV_026_FAIL_FOOTER_RE.match(line)
    if m026:
        return {
            "kind": "0.0.26",
            "orig": orig,
            "line": line,
            "failing": int(m026.group("failing")),
            "skipped": int(m026.group("skipped")),
            "warning_count": 0,
        }

    m026_pass = BLOOD_DEV_026_ASSET_PASS_FOOTER_RE.match(line)
    if m026_pass:
        if m026_pass.group("assets") == "1" and m026_pass.group("skipped") == "0":
            return {
                "kind": "pass",
                "orig": orig,
                "line": line,
                "failing": 0,
                "skipped": 0,
                "warning_count": 0,
                "asset_count": 1,
                "require_ok_records": True,
            }
        return {"kind": "unrecognized_pass_footer", "orig": orig, "line": line}

    mpass = BLOOD_DEV_026_PASS_FOOTER_RE.match(line)
    if mpass:
        body = (
            mpass.group("body_colon")
            if mpass.group("body_colon") is not None
            else mpass.group("body_paren")
        )
        body_clean = BLOOD_DEV_ZERO_FOOTER_TOKEN_RE.sub("", body)
        if body_clean != body and BLOOD_DEV_FOOTER_SEPARATORS_RE.match(body_clean):
            return {
                "kind": "pass",
                "orig": orig,
                "line": line,
                "failing": 0,
                "skipped": 0,
                "warning_count": 0,
            }
        return {"kind": "unrecognized_pass_footer", "orig": orig, "line": line}

    if (
        BLOOD_DEV_SUMMARY_FOOTER_RE.match(line)
        and not BLOOD_DEV_FOOTER_FORBIDDEN_RE.search(line)
    ):
        pairs = list(BLOOD_DEV_LEGACY_FOOTER_PAIR_RE.finditer(line))
        if not pairs:
            return {"kind": "unrecognized_failure_footer", "orig": orig, "line": line}
        primary_counts: list[int] = []
        warning_counts: list[int] = []
        skipped_counts: list[int] = []
        for pm in pairs:
            num = int(pm.group("num"))
            kind = pm.group("kind").lower()
            if kind in ("warning", "warnings"):
                warning_counts.append(num)
            elif kind == "skipped":
                skipped_counts.append(num)
            else:
                primary_counts.append(num)
        if len(primary_counts) != 1:
            return {"kind": "unrecognized_failure_footer", "orig": orig, "line": line}
        return {
            "kind": "legacy",
            "orig": orig,
            "line": line,
            "failing": primary_counts[0],
            "skipped": sum(skipped_counts),
            "warning_count": sum(warning_counts),
        }

    if BLOOD_DEV_RELEASE_CHECK_FOOTER_PREFIX_RE.match(line):
        return {"kind": "unrecognized_failure_footer", "orig": orig, "line": line}
    return None


def classify_blood_dev_output(
    *,
    artifact_name: str,
    is_openssl_app: bool,
    exit_code: int,
    combined_output: str,
    binary_mojang_users_hits: list[str],
    binary_unexpected_users_hits: list[str],
    binary_ossl_needed: list[str],
    target_bin_paths: tuple[str, ...] = (),
    binary_private_path_hits: Optional[list[str]] = None,
    binary_users_proof: Optional[dict[str, Any]] = None,
    expected_target: Optional[str] = None,
    max_glibc_str: Optional[str] = None,
    aarch64_sysroot: Optional[str] = None,
) -> dict[str, Any]:
    """Classify unmodified blood-dev release-check output without suppressing errors.

    Only exact occurrences of the checked target binary path(s) are redacted to
    `<TARGET_BIN>` before matching blood-dev output lines (never in binary strings).
    Output is inspected on both exit_code == 0 and exit_code != 0:
      - Explicitly validates observed 0.0.26 positive (`ok`) records (requiring
        decoded >= 1 for ISA checks) and rejects skips/partials/warnings/unknown
        finding-like `ok` lines.
      - Strictly validates 0.0.26 and legacy footer counts (skipped == 0,
        failing == classified count on nonzero exit, no duplicate/conflicting
        footers, required 0.0.26 footer when structured lines appear on nonzero
        exit).
      - Accepts shared_system_openssl3 only on xbeichen/xbeichen_proxy with
        verified DT_NEEDED and exact 0.0.26 [deps] or legacy phrasing.
      - Accepts full lowercase /users/profiles/minecraft/ only with corroborated
        binary Mojang hits, zero unexpected /users/ hits, zero private path hits,
        and valid binary_users_proof (if provided).
      - Accepts exact 0.0.26 truncated `: /users/p` marker only with complete,
        independently re-verified binary_users_proof plus corroborating hits.
    Anything else is recorded as unclassified_failure and fails closed.
    """
    allowed_artifacts = _allowed_artifact_labels(artifact_name)
    classified_ok: list[str] = []
    classified_ossl: list[str] = []
    classified_mojang: list[str] = []
    classified_footers: list[str] = []
    parsed_footers: list[dict[str, Any]] = []
    unclassified: list[str] = []
    saw_026_structured = False
    saw_026_ok_deps = False

    priv_hits_present = bool(binary_private_path_hits)
    mojang_hits_ok = _all_valid_mojang_hits(binary_mojang_users_hits)
    proof_valid = _is_valid_binary_users_proof(binary_users_proof)

    for raw_line in combined_output.splitlines():
        orig = raw_line.strip()
        if not orig:
            continue
        line = _redact_target_bin_paths(orig, target_bin_paths)
        if BLOOD_DEV_026_STRUCTURED_LINE_RE.match(line):
            saw_026_structured = True

        # 0. Exact 0.0.26 single-asset header line (target/artifact checked strictly).
        if match_026_header_line(line, allowed_artifacts, expected_target=expected_target):
            continue

        # 1. Explicit 0.0.26 positive (`ok`) record validation; reject all unknown/skipped `ok` lines.
        if BLOOD_DEV_OK_PREFIX_RE.match(line):
            if (
                _match_026_ok_line(
                    line,
                    allowed_artifacts,
                    expected_target=expected_target,
                    max_glibc_str=max_glibc_str,
                    aarch64_sysroot=aarch64_sysroot,
                )
                and not BLOOD_DEV_OK_REJECT_RE.search(line)
            ):
                classified_ok.append(orig[:240])
                continue
            m_deps = BLOOD_DEV_026_OK_DEPS_RE.match(line)
            if (
                m_deps
                and m_deps.group("art") in allowed_artifacts
                and exit_code == 0
                and not binary_ossl_needed
                and not saw_026_ok_deps
                and not BLOOD_DEV_OK_REJECT_RE.search(line)
            ):
                saw_026_ok_deps = True
                classified_ok.append(orig[:240])
                continue
            unclassified.append(orig[:240])
            continue

        # 2. Hold structured/legacy footers for strict cross-validation after the scan.
        footer = _parse_footer_line(line, orig)
        if footer is not None:
            parsed_footers.append(footer)
            continue

        # 3. On exit_code == 0, fail closed on any remaining unrecognized/skip/warn/error/fail line.
        if exit_code == 0:
            unclassified.append(orig[:240])
            continue

        # 4. Exact 0.0.26 truncated `: /users/p` marker (requires definitive complete binary proof).
        m_up = BLOOD_DEV_026_USERS_P_LEAK_RE.match(line)
        if m_up:
            if (
                m_up.group("art") in allowed_artifacts
                and m_up.group("art2") in allowed_artifacts
                and proof_valid
                and mojang_hits_ok
                and not binary_unexpected_users_hits
                and not priv_hits_present
            ):
                classified_mojang.append(orig[:240])
            else:
                unclassified.append(orig[:240])
            continue

        # 5. Strict full lowercase /users/profiles/minecraft/ false-positive match.
        u = classify_users_occurrences_in_line(line)
        if u["has_users"]:
            struct_ok = True
            fail_body = line
            m_sf = BLOOD_DEV_026_STRUCTURED_FAIL_RE.match(line)
            if m_sf:
                fail_body = m_sf.group("body")
                m_art2 = BLOOD_DEV_026_STRINGS_REF_ART_RE.search(line)
                struct_ok = (
                    m_sf.group("art") in allowed_artifacts
                    and m_sf.group("tag") == "leak"
                    and (m_art2 is None or m_art2.group("art2") in allowed_artifacts)
                )
            else:
                if re.match(r"^FAIL:\s*", line, re.IGNORECASE):
                    fail_body = re.sub(r"^FAIL:\s*", "", line, flags=re.IGNORECASE)
                m_lp = BLOOD_DEV_LEGACY_PREFIX_ART_RE.match(line)
                if m_lp:
                    struct_ok = m_lp.group("art") in allowed_artifacts
            if (
                struct_ok
                and u["all_mojang_api"]
                and not BLOOD_DEV_NON_USERS_BLOCKER_RE.search(line)
                and not BLOOD_DEV_OK_REJECT_RE.search(fail_body)
                and ";" not in fail_body
                and "(" not in fail_body
                and ")" not in fail_body
                and mojang_hits_ok
                and not binary_unexpected_users_hits
                and not priv_hits_present
                and (binary_users_proof is None or proof_valid)
            ):
                classified_mojang.append(orig[:240])
            else:
                unclassified.append(orig[:240])
            continue

        # 6. Strict shared system OpenSSL 3 linkage match (0.0.26 [deps] or legacy phrasing).
        m_ossl_026 = BLOOD_DEV_026_OSSL_DEPS_FAIL_RE.match(line)
        if m_ossl_026:
            if (
                is_openssl_app
                and m_ossl_026.group("art") in allowed_artifacts
                and m_ossl_026.group("soname") in binary_ossl_needed
            ):
                classified_ossl.append(orig[:240])
            else:
                unclassified.append(orig[:240])
            continue

        m_ossl_leg = BLOOD_DEV_LEGACY_OSSL_FAIL_RE.match(line)
        if m_ossl_leg:
            leg_art = m_ossl_leg.group("art")
            if (
                is_openssl_app
                and (leg_art is None or leg_art in allowed_artifacts)
                and m_ossl_leg.group("soname") in binary_ossl_needed
            ):
                classified_ossl.append(orig[:240])
            else:
                unclassified.append(orig[:240])
            continue

        # 7. Fail closed on every other finding/error/skip/warn line.
        unclassified.append(orig[:240])

    classified_count = len(classified_ossl) + len(classified_mojang)
    footer_validation: dict[str, Any] = {
        "present": bool(parsed_footers),
        "required": bool(exit_code != 0 and saw_026_structured),
        "format": None,
        "count": len(parsed_footers),
        "failing_count": None,
        "skipped_count": None,
        "classified_finding_count": classified_count,
        "valid": True,
        "reason": None,
    }

    if len(parsed_footers) > 1:
        for pf in parsed_footers:
            unclassified.append(pf["orig"][:240])
        footer_validation.update({
            "format": "multiple",
            "valid": False,
            "reason": "duplicate or conflicting summary footers",
        })
    elif len(parsed_footers) == 1:
        pf = parsed_footers[0]
        pf_kind = pf["kind"]
        pf_fail = pf.get("failing")
        pf_skip = pf.get("skipped")
        footer_validation.update({
            "format": pf_kind,
            "failing_count": pf_fail,
            "skipped_count": pf_skip,
        })
        if exit_code == 0:
            if pf_kind == "pass" and not unclassified:
                if pf.get("require_ok_records") and not classified_ok:
                    unclassified.append(pf["orig"][:240])
                    footer_validation.update({
                        "valid": False,
                        "reason": "0.0.26 pass footer requires at least one validated ok record",
                    })
                else:
                    classified_footers.append(pf["orig"][:240])
                    footer_validation.update({"valid": True, "reason": None})
            else:
                unclassified.append(pf["orig"][:240])
                reason = (
                    "unclassified failures present alongside pass footer"
                    if pf_kind == "pass"
                    else "failure or invalid summary footer on exit_code 0"
                )
                footer_validation.update({"valid": False, "reason": reason})
        else:
            invalid_reason: Optional[str] = None
            if pf_kind not in ("0.0.26", "legacy"):
                invalid_reason = "unrecognized summary footer"
            elif saw_026_structured and pf_kind != "0.0.26":
                invalid_reason = "expected 0.0.26 summary footer for structured check output"
            elif pf_skip != 0:
                invalid_reason = f"nonzero skipped count ({pf_skip})"
            elif pf.get("warning_count", 0) > 0:
                invalid_reason = f"nonzero warning count ({pf['warning_count']})"
            elif pf_fail is None or pf_fail < 1:
                invalid_reason = f"failing count must be >= 1 on nonzero exit (got {pf_fail})"
            elif pf_fail != classified_count:
                invalid_reason = (
                    f"footer failing count ({pf_fail}) != classified finding count ({classified_count})"
                )
            elif unclassified:
                invalid_reason = "unclassified failures present alongside summary footer"

            if invalid_reason is None:
                classified_footers.append(pf["orig"][:240])
                footer_validation.update({"valid": True, "reason": None})
            else:
                unclassified.append(pf["orig"][:240])
                footer_validation.update({"valid": False, "reason": invalid_reason})
    elif exit_code != 0 and saw_026_structured:
        unclassified.append(f"{artifact_name}: missing 0.0.26 release-check summary footer")
        footer_validation.update({
            "valid": False,
            "reason": "missing 0.0.26 summary footer",
        })

    if exit_code == 0:
        status = "pass" if (not unclassified and footer_validation["valid"]) else "unclassified_failure"
    else:
        if not classified_ossl and not classified_mojang and not unclassified:
            unclassified.append(
                f"{artifact_name}: blood-dev release-check exited {exit_code} with no classifiable finding lines"
            )
        status = (
            "classified_blockers_only"
            if (not unclassified and footer_validation["valid"])
            else "unclassified_failure"
        )

    return {
        "raw_exit_code": exit_code,
        "status": status,
        "classified_ok_records": classified_ok,
        "classified_shared_openssl3": classified_ossl,
        "classified_mojang_users_fp": classified_mojang,
        "classified_summary_footers": classified_footers,
        "footer_validation": footer_validation,
        "unclassified_failures": unclassified,
    }


def _resolve_allowed_lib_prefixes(extra_prefix: Optional[str]) -> tuple[Path, ...]:
    prefixes = [Path("/lib"), Path("/lib64"), Path("/usr/lib"), Path("/usr/lib64"), Path("/usr/local/lib")]
    if extra_prefix:
        p = Path(extra_prefix).expanduser().resolve()
        prefixes.append(p)
    return tuple(prefixes)


LDD_VDSO_NAMES = frozenset({"linux-vdso.so.1", "linux-vdso64.so.1", "linux-gate.so.1"})


def _is_under_any(path: Path, roots: tuple[Path, ...]) -> bool:
    rp = path.resolve(strict=False)
    for r in roots:
        rr = r.resolve(strict=False)
        if rp == rr or rr in rp.parents:
            return True
    return False


def _is_under_bundle(path: Path, bundle_real: Path, bundle_lex: Path) -> bool:
    """Return True if path resolves into bundle_dir or lexically traverses it (incl. symlinks)."""
    norm = Path(os.path.normpath(os.fspath(path)))
    for root in (bundle_real, bundle_lex):
        rn = Path(os.path.normpath(os.fspath(root)))
        if norm == rn or rn in norm.parents:
            return True
    if _is_under_any(path, (bundle_real,)):
        return True
    return any(p.resolve(strict=False) == bundle_real for p in (norm, *norm.parents))


def inspect_elf_artifact(
    path: Path,
    *,
    rel_name: str,
    kind: str,  # "app_openssl", "app_pure", "plugin"
    expected_arch: str,
    max_glibc: tuple[int, int],
    bundle_dir: Path,
    forbidden_local_paths: tuple[str, ...],
    openssl_prefix: Optional[str],
) -> dict[str, Any]:
    issues: list[str] = []
    warnings: list[str] = []
    expected_machine = ELF_MACHINES[expected_arch]

    if path.is_symlink() or not path.is_file() or path.stat().st_size <= 0:
        return {
            "name": rel_name,
            "kind": kind,
            "ok": False,
            "issues": [f"{rel_name}: expected regular non-symlink nonempty file"],
            "warnings": [],
        }

    try:
        ei_class, ei_data, e_machine = parse_elf_header_bytes(path)
    except Exception as exc:
        return {
            "name": rel_name,
            "kind": kind,
            "ok": False,
            "issues": [str(exc)],
            "warnings": [],
        }
    if e_machine != expected_machine:
        issues.append(f"{rel_name}: ELF e_machine mismatch: expected {expected_machine}, got {e_machine}")

    dyn = read_elf_dynamic(path)
    relr_sections = read_elf_relr_sections(path)
    needed = dyn["needed"]
    unexpected_needed: list[str] = []
    forbidden_needed: list[str] = []
    ossl_needed: list[str] = []
    for lib in needed:
        if "/" in lib:
            unexpected_needed.append(f"{lib} (non-SONAME path)")
            continue
        if FORBIDDEN_NEEDED_RE.search(lib):
            forbidden_needed.append(lib)
            continue
        if lib in ALLOWED_OPENSSL3_NEEDED:
            ossl_needed.append(lib)
            if kind != "app_openssl":
                unexpected_needed.append(f"{lib} (unexpected OpenSSL linkage in {kind})")
            continue
        if not ALLOWED_BASE_NEEDED_RE.match(lib):
            unexpected_needed.append(lib)

    if forbidden_needed:
        issues.append(f"{rel_name}: forbidden DT_NEEDED libraries: {forbidden_needed}")
    if unexpected_needed:
        issues.append(f"{rel_name}: unexpected DT_NEEDED libraries: {unexpected_needed}")
    # Profile-specific OpenSSL 3 linkage (dynamic vs static) is evaluated separately in
    # evaluate_profiles() so --profile strict can pass on real static OpenSSL 3 builds.

    rpath_entries = dyn["rpath"] + dyn["runpath"]
    if rpath_entries:
        issues.append(f"{rel_name}: unexpected RPATH/RUNPATH present (portable Linux forbids embedded rpaths): {rpath_entries}")

    verneed = read_elf_verneed(path)
    issues.extend(detect_relr_issues(rel_name, dyn, relr_sections, verneed))
    if verneed["glibc_private"]:
        issues.append(f"{rel_name}: requires non-portable GLIBC_PRIVATE symbol version")
    non_relr_unparsed_glibc = [
        v for v in verneed.get("glibc_unparsed_versions", []) if v != elf_policy.GLIBC_ABI_DT_RELR
    ]
    if non_relr_unparsed_glibc:
        issues.append(
            f"{rel_name}: unsupported/unparsed GLIBC symbol version requirement(s): {non_relr_unparsed_glibc}"
        )
    gmax = verneed["glibc_max_tuple"]
    if gmax is not None and (gmax[0], gmax[1], gmax[2]) > (max_glibc[0], max_glibc[1], 0):
        issues.append(
            f"{rel_name}: requires GLIBC_{verneed['glibc_max']}, exceeding max-glibc {max_glibc[0]}.{max_glibc[1]}"
        )
    omax = verneed["openssl_max_tuple"]
    if omax is not None and (omax[0], omax[1]) > (3, 0):
        warnings.append(
            f"{rel_name}: requires OpenSSL symbol version OPENSSL_{verneed['openssl_max']} "
            "(newer than OpenSSL 3.0.x baseline on Ubuntu 22.04/24.04)"
        )

    # Check ldd resolution (zero missing, zero unrecognized diagnostics, zero bundled/copied .so files).
    ldd_bin = require_tool("ldd")
    ldd_proc = run_cmd([ldd_bin, "--", str(path)])
    ldd_info = parse_ldd_output(ldd_proc.stdout)
    if ldd_proc.returncode != 0:
        issues.append(f"{rel_name}: ldd failed (rc={ldd_proc.returncode}): {(ldd_proc.stderr or ldd_proc.stdout).strip()}")
    if ldd_proc.stderr.strip():
        issues.append(f"{rel_name}: ldd emitted unexpected diagnostic(s): {ldd_proc.stderr.strip()[:240]}")
    if ldd_info["unrecognized"]:
        issues.append(f"{rel_name}: unrecognized ldd output line(s): {ldd_info['unrecognized']}")
    if ldd_info["statically_linked"] and needed:
        issues.append(f"{rel_name}: ldd reported statically linked despite DT_NEEDED={needed}")
    if not ldd_info["entries"] and not ldd_info["statically_linked"] and ldd_proc.returncode == 0:
        issues.append(f"{rel_name}: ldd returned empty output for ELF artifact")
    if ldd_info["missing"]:
        issues.append(f"{rel_name}: unresolved dynamic libraries via ldd: {ldd_info['missing']}")

    allowed_lib_roots = _resolve_allowed_lib_prefixes(openssl_prefix)
    bundle_real = bundle_dir.resolve()
    bundle_lex = Path(os.path.normpath(os.fspath(bundle_dir.absolute())))
    copied_or_non_system: list[str] = []
    for ent in ldd_info["entries"]:
        res = ent["resolved"]
        if res == "not found":
            continue
        if ent["name"] == res and res in LDD_VDSO_NAMES:
            continue
        if not res.startswith("/"):
            copied_or_non_system.append(
                f"{ent['name']} -> {res} (non-absolute/relative library path forbidden)"
            )
            continue
        rp = Path(res)
        if _is_under_bundle(rp, bundle_real, bundle_lex):
            copied_or_non_system.append(f"{ent['name']} -> {res} (bundled/copied dep forbidden)")
        elif not _is_under_any(rp, allowed_lib_roots):
            copied_or_non_system.append(f"{ent['name']} -> {res} (non-system library path)")
    if copied_or_non_system:
        issues.append(f"{rel_name}: invalid resolved library paths: {copied_or_non_system}")

    # Dynamic symbol hygiene: zero native Bedrock symbols.
    nm_bin = require_tool("nm")
    nm_def = run_cmd([nm_bin, "--defined-only", "--", str(path)])
    nm_dyn = run_cmd([nm_bin, "-D", "--", str(path)])
    bedrock_syms: list[str] = []
    for line in (nm_def.stdout + "\n" + nm_dyn.stdout).splitlines():
        if BEDROCK_SYMBOL_RE.search(line):
            bedrock_syms.append(line.strip())
            if len(bedrock_syms) >= 5:
                break
    if bedrock_syms:
        issues.append(f"{rel_name}: native Bedrock symbol(s) detected: {bedrock_syms}")

    # String scan (private paths, Bedrock strings, strict /users/ classification),
    # complete raw-byte /users/ proof, and optional static OpenSSL 3 evidence.
    strings_bin = require_tool("strings")
    strings_proc = run_cmd([strings_bin, "--", str(path)])
    if strings_proc.returncode != 0:
        raise RuntimeError(f"strings failed on {path}: {strings_proc.stderr.strip()}")
    raw_bytes = path.read_bytes()
    str_scan = _scan_strings_text(strings_proc.stdout, forbidden_local_paths=forbidden_local_paths)
    users_proof = build_binary_users_proof(
        raw_bytes,
        strings_text=strings_proc.stdout,
        forbidden_local_paths=forbidden_local_paths,
    )
    str_scan["users_proof"] = users_proof
    static_ossl = (
        detect_static_openssl3_evidence(strings_proc.stdout, nm_def.stdout)
        if kind == "app_openssl"
        else {"detected": False, "version_strings": [], "defined_symbols": []}
    )
    if str_scan["bedrock_hits"]:
        issues.append(f"{rel_name}: native Bedrock identifier string(s): {str_scan['bedrock_hits']}")
    if str_scan["private_path_hits"]:
        issues.append(f"{rel_name}: private/build path leak(s): {str_scan['private_path_hits']}")
    elif users_proof["raw_private_path_count"] > 0:
        issues.append(
            f"{rel_name}: raw-byte private/build path leak(s) detected: "
            f"count={users_proof['raw_private_path_count']}"
        )
    if str_scan["unexpected_users_hits"]:
        issues.append(
            f"{rel_name}: non-Mojang /users/ string(s) detected (FAIL CLOSED): {str_scan['unexpected_users_hits']}"
        )
    if users_proof["raw_users_unexpected_count"] > 0:
        issues.append(
            f"{rel_name}: raw-byte non-Mojang /users/ occurrence(s) detected (FAIL CLOSED): "
            f"count={users_proof['raw_users_unexpected_count']}"
        )
    if users_proof["raw_users_utf16_count"] > 0:
        issues.append(
            f"{rel_name}: UTF-16 /users/ occurrence(s) detected (FAIL CLOSED): "
            f"count={users_proof['raw_users_utf16_count']}"
        )

    return {
        "name": rel_name,
        "kind": kind,
        "ok": not issues,
        "elf": {"class": ei_class, "data": ei_data, "e_machine": e_machine},
        "dt_needed": needed,
        "openssl3_needed": ossl_needed,
        "static_openssl3_evidence": static_ossl,
        "rpath": dyn["rpath"],
        "runpath": dyn["runpath"],
        "relr": {
            "dynamic_tags": dyn["relr"],
            "sections": relr_sections,
            "glibc_abi_dt_relr": verneed["glibc_abi_dt_relr"],
        },
        "verneed": verneed,
        "ldd": ldd_info,
        "strings": str_scan,
        "issues": issues,
        "warnings": warnings,
    }


def check_geyser_policy(bundle_dir: Path, repo_root: Path) -> dict[str, Any]:
    issues: list[str] = []
    warnings: list[str] = []

    launcher = bundle_dir / "beichenmc-geyser"
    repo_launcher = repo_root / "deploy" / "release" / "beichenmc-geyser"
    if launcher.is_symlink() or not launcher.is_file():
        issues.append("missing regular non-symlink beichenmc-geyser launcher")
    else:
        raw = launcher.read_bytes()
        if b"\r" in raw:
            issues.append("beichenmc-geyser contains CRLF line endings")
        if not (os.stat(launcher).st_mode & 0o111):
            issues.append("beichenmc-geyser is not executable")
        bash_check = run_cmd([require_tool("bash"), "-n", "--", str(launcher)])
        if bash_check.returncode != 0:
            issues.append(f"beichenmc-geyser failed bash -n: {bash_check.stderr.strip()}")
        if repo_launcher.is_file() and raw != repo_launcher.read_bytes():
            issues.append("staged beichenmc-geyser differs from deploy/release/beichenmc-geyser")

    geyser_doc = bundle_dir / "docs" / "GEYSER.md"
    if geyser_doc.is_symlink() or not geyser_doc.is_file() or geyser_doc.stat().st_size <= 0:
        issues.append("missing regular non-symlink docs/GEYSER.md")
    else:
        text = geyser_doc.read_text(encoding="utf-8", errors="replace")
        for token in ("Geyser Standalone", "Java 21", "Python 3", "PyYAML", "none are bundled"):
            if token not in text:
                issues.append(f"docs/GEYSER.md missing required policy statement: {token!r}")

    lic = bundle_dir / "LICENSE"
    if lic.is_symlink() or not lic.is_file() or "MIT License" not in lic.read_text(encoding="utf-8", errors="replace"):
        issues.append("LICENSE missing or does not contain 'MIT License'")

    # Reject any bundled JAR/config/Bedrock/Geyser files or copied .so libraries anywhere in the bundle.
    for entry in sorted(bundle_dir.rglob("*")):
        rel = entry.relative_to(bundle_dir).as_posix()
        if entry.is_symlink():
            issues.append(f"symlink forbidden in bundle: {rel}")
            continue
        if not entry.is_file():
            continue
        low_parts = [p.lower() for p in entry.relative_to(bundle_dir).parts]
        name_low = low_parts[-1]
        if any(p in ("bedrock", "floodgate", "geyser") for p in low_parts):
            issues.append(f"forbidden Geyser/Bedrock directory or file bundled: {rel}")
        if name_low.endswith((".jar", ".class", ".zlib", ".wasm", ".wat")):
            issues.append(f"forbidden non-MIT/runtime archive bundled: {rel}")
        if name_low in ("geyser-standalone.jar", "config.yml", "vanilla-data", "en_us.json", "eula.txt"):
            issues.append(f"forbidden operator-supplied file bundled: {rel}")
        if name_low.endswith(".so") or ".so." in name_low:
            if not (len(low_parts) == 2 and low_parts[0] == "plugins" and name_low.endswith(".so")):
                issues.append(f"copied/unexpected shared library bundled (zero copied deps allowed): {rel}")

    # Verify source manifests keep native Bedrock/Geyser packages excluded.
    for rel_mf in ("apps/xbeichen_proxy/package.blood", "pkg/xb_proxy_core/package.blood"):
        mf = repo_root / rel_mf
        if not mf.is_file():
            warnings.append(f"repo manifest not found for Geyser source check: {rel_mf}")
            continue
        text = mf.read_text(encoding="utf-8", errors="replace")
        no_comments = re.sub(r"//.*", "", text)
        if BEDROCK_SYMBOL_RE.search(no_comments):
            issues.append(f"{rel_mf}: forbidden native Bedrock/Geyser dependency declared")

    # Run repo's own Geyser add-on self-test against the staged launcher.
    geyser_test_script = repo_root / "tools" / "test_geyser_addon.py"
    selftest_result: dict[str, Any] = {"ran": False}
    if geyser_test_script.is_file() and launcher.is_file():
        proc = run_cmd([sys.executable, str(geyser_test_script), "--self-test", "--launcher", str(launcher)])
        selftest_result = {
            "ran": True,
            "exit_code": proc.returncode,
            "summary": (proc.stdout + proc.stderr).strip().splitlines()[-3:],
        }
        if proc.returncode != 0:
            issues.append(f"tools/test_geyser_addon.py --self-test failed (rc={proc.returncode})")
        if not os.environ.get("GEYSER_STANDALONE_JAR"):
            warnings.append("GEYSER_STANDALONE_JAR unset: test_missing_config in test_geyser_addon.py skipped")
    else:
        issues.append("missing tools/test_geyser_addon.py or staged beichenmc-geyser")

    return {
        "ok": not issues,
        "test_geyser_addon": selftest_result,
        "issues": issues,
        "warnings": warnings,
    }


def detect_plugin_set(bundle_dir: Path, requested: str) -> tuple[str, frozenset[str]]:
    plugins_dir = bundle_dir / "plugins"
    if not plugins_dir.is_dir():
        raise ValueError(f"missing plugins directory: {plugins_dir}")
    found = frozenset(
        p.name for p in plugins_dir.iterdir()
        if not p.is_symlink() and p.is_file() and p.name.endswith(".so")
    )
    if requested == "auto":
        if found == repo_archive.REQUIRED_PLUGINS:
            return "full", repo_archive.REQUIRED_PLUGINS
        if found == repo_archive.PRIORITY_PLUGINS:
            return "priority", repo_archive.PRIORITY_PLUGINS
        raise ValueError(
            f"plugins/*.so ({len(found)}) matches neither full (27) nor priority (14): "
            f"extra_vs_full={sorted(found - repo_archive.REQUIRED_PLUGINS)}, "
            f"missing_vs_priority={sorted(repo_archive.PRIORITY_PLUGINS - found)}"
        )
    expected, _ = repo_archive._resolve_plugin_set(requested)
    return requested, expected


def collect_strict_blockers(
    *,
    repo_root: Path,
    openssl_probe: dict[str, Any],
    app_reports: list[dict[str, Any]],
    blood_dev_reports: list[dict[str, Any]],
    strict_ok: bool = False,
) -> list[dict[str, Any]]:
    blockers: list[dict[str, Any]] = []
    for rep in app_reports:
        if rep.get("openssl3_needed"):
            blockers.append({
                "id": f"dynamic-openssl3:{rep['name']}",
                "category": "shared_system_openssl3",
                "artifact": rep["name"],
                "detail": (
                    f"links dynamically to {rep['openssl3_needed']}; "
                    "pkg/xb_ossl/package.blood:8, pkg/xb_http_tls/package.blood:17, and "
                    "pkg/xb_plugins/package.blood:28 request bare ['ssl','crypto'] / ['crypto'] "
                    "(enforced by tools/check-arch.sh:2111-2120 and tools/pre_public_audit.py:163-167)"
                ),
            })
        elif rep.get("kind") == "app_openssl" and not rep.get("static_openssl3_evidence", {}).get("detected"):
            blockers.append({
                "id": f"missing-openssl3:{rep['name']}",
                "category": "missing_or_stub_openssl3",
                "artifact": rep["name"],
                "detail": (
                    "neither dynamic libssl.so.3/libcrypto.so.3 DT_NEEDED nor real static "
                    "OpenSSL 3 evidence (OpenSSL 3.x.y banner or SSL_CTX_new+EVP_DigestInit_ex) found"
                ),
            })

    if not strict_ok:
        static_a = openssl_probe.get("static_libs_present", {})
        has_static_a = bool(static_a.get("libssl.a") and static_a.get("libcrypto.a"))
        blockers.append({
            "id": "static-openssl3-policy-and-toolchain",
            "category": "static_openssl3_blocker",
            "artifact": "build-policy",
            "detail": (
                f"host static archives present={has_static_a} ({static_a}); "
                "even with .a files present, static OpenSSL 3 requires manifest/toolchain/audit changes "
                "and trades off OS-managed OpenSSL CVE patching (SECURITY.md:35, docs/PROXY_SETUP.md:390)"
            ),
        })

    for bd in blood_dev_reports:
        if bd["raw_exit_code"] != 0:
            blockers.append({
                "id": f"blood-dev-strict:{bd['artifact']}",
                "category": "blood_dev_strict_nonzero",
                "artifact": bd["artifact"],
                "raw_exit_code": bd["raw_exit_code"],
                "detail": (
                    f"blood-dev release-check --strict exited {bd['raw_exit_code']}: "
                    f"shared_ossl={len(bd['classified_shared_openssl3'])}, "
                    f"mojang_users_fp={len(bd['classified_mojang_users_fp'])}, "
                    f"footers={len(bd.get('classified_summary_footers', []))}, "
                    f"unclassified={len(bd['unclassified_failures'])}"
                ),
            })

    # Check whether pkg/xb_http_tls/c_shim/xb_http_tls.c still lacks OPENSSL_NO_FILENAMES.
    http_tls_c = repo_root / "pkg" / "xb_http_tls" / "c_shim" / "xb_http_tls.c"
    if http_tls_c.is_file():
        if "OPENSSL_NO_FILENAMES" not in http_tls_c.read_text(encoding="utf-8", errors="replace"):
            blockers.append({
                "id": "http-tls-missing-openssl-no-filenames",
                "category": "informational_build_path_hygiene" if strict_ok else "build_path_hygiene_risk",
                "artifact": "pkg/xb_http_tls/c_shim/xb_http_tls.c",
                "detail": (
                    "does not define OPENSSL_NO_FILENAMES 1 (unlike pkg/xb_ossl/c_shim/xb_ossl.c:14-15); "
                    "OpenSSL macros expanding OPENSSL_FILE may embed build paths"
                ),
            })

    blockers.append({
        "id": "runtime-dlopen-auth-deps",
        "category": "informational_dlopen_surface",
        "artifact": "xbeichen_proxy",
        "detail": (
            "optional [auth] hybrid/offline modes lazily dlopen() "
            + ", ".join(f"{name} ({loc})" for name, loc in OPTIONAL_AUTH_DLOPEN_SONAMES)
            + "; not in DT_NEEDED by default"
        ),
    })
    return blockers


def evaluate_profiles(
    *,
    profile: str,
    common_issues: list[str],
    openssl_probe_ok: bool,
    openssl_probe_issues: list[str],
    app_reports: list[dict[str, Any]],
    plugin_reports: list[dict[str, Any]],
    blood_dev_reports: list[dict[str, Any]],
) -> dict[str, Any]:
    """Compute disjoint shared-openssl3 vs strict verdicts and exit code."""
    all_bd_native_zero = all(bd["raw_exit_code"] == 0 for bd in blood_dev_reports)
    any_dynamic_ossl = any(bool(rep.get("openssl3_needed")) for rep in (*app_reports, *plugin_reports))

    bd_extra_issues: list[str] = []
    all_bd_clean_pass = True
    for bd in blood_dev_reports:
        rc = bd["raw_exit_code"]
        art = bd.get("artifact", "<unknown>")
        uncls = list(bd.get("unclassified_failures") or [])
        if rc == 0:
            status = bd.get("status", "pass")
            if status != "pass":
                all_bd_clean_pass = False
                bd_extra_issues.append(f"{art}: blood-dev exited 0 but status={status!r}")
            if uncls:
                all_bd_clean_pass = False
                for line in uncls:
                    bd_extra_issues.append(f"{art}: {line}")
        else:
            all_bd_clean_pass = False
            if "status" in bd and bd["status"] != "classified_blockers_only":
                bd_extra_issues.append(f"{art}: blood-dev exited {rc} with status={bd['status']!r}")
            for line in uncls:
                bd_extra_issues.append(f"{art}: {line}")

    shared_ossl_issues = list(common_issues)
    for msg in bd_extra_issues:
        if msg not in shared_ossl_issues:
            shared_ossl_issues.append(msg)
    if not openssl_probe_ok:
        shared_ossl_issues.extend(openssl_probe_issues)
    for rep in app_reports:
        if rep.get("kind") != "app_openssl":
            continue
        missing = [s for s in REQUIRED_OPENSSL3_SONAMES if s not in rep.get("openssl3_needed", [])]
        if missing:
            shared_ossl_issues.append(
                f"{rep['name']}: missing required real OpenSSL 3 DT_NEEDED SONAMEs: {missing}"
            )
    shared_ossl_ok = not shared_ossl_issues

    static_ossl_issues = list(common_issues)
    for msg in bd_extra_issues:
        if msg not in static_ossl_issues:
            static_ossl_issues.append(msg)
    for rep in app_reports:
        if rep.get("kind") != "app_openssl":
            continue
        if rep.get("openssl3_needed"):
            static_ossl_issues.append(
                f"{rep['name']}: dynamic OpenSSL 3 DT_NEEDED present: {rep['openssl3_needed']}"
            )
        elif not rep.get("static_openssl3_evidence", {}).get("detected"):
            static_ossl_issues.append(
                f"{rep['name']}: missing real static OpenSSL 3 evidence (refusing stub/absent TLS)"
            )
    for rep in plugin_reports:
        if rep.get("openssl3_needed"):
            static_ossl_issues.append(
                f"{rep['name']}: dynamic OpenSSL 3 DT_NEEDED present: {rep['openssl3_needed']}"
            )
    if not all_bd_native_zero:
        static_ossl_issues.append("blood-dev release-check --strict returned nonzero exit code")
    strict_ok = (
        (not static_ossl_issues)
        and all_bd_native_zero
        and all_bd_clean_pass
        and (not any_dynamic_ossl)
    )

    if strict_ok:
        strict_verdict = "PASS"
        if profile == "shared-openssl3":
            shared_verdict = "FAIL"
            exit_code = EXIT_FAIL
        else:
            shared_verdict = "N/A (static OpenSSL 3)"
            exit_code = EXIT_OK
    elif shared_ossl_ok:
        shared_verdict = "PASS"
        strict_verdict = "HOLD"
        exit_code = EXIT_OK if profile == "shared-openssl3" else EXIT_STRICT_HOLD
    else:
        shared_verdict = "FAIL"
        strict_verdict = "FAIL"
        exit_code = EXIT_FAIL

    return {
        "exit_code": exit_code,
        "shared_ossl_ok": shared_ossl_ok,
        "strict_ok": strict_ok,
        "shared_verdict": shared_verdict,
        "strict_verdict": strict_verdict,
        "shared_ossl_issues": shared_ossl_issues,
        "static_ossl_issues": static_ossl_issues,
        "all_bd_native_zero": all_bd_native_zero,
        "any_dynamic_ossl": any_dynamic_ossl,
    }


def verify_bundle(
    *,
    bundle_dir: Path,
    report_dir: Path,
    repo_root: Path,
    arch: str,
    plugin_set_req: str,
    max_glibc_str: str,
    profile: str,
    blood_dev: str,
    openssl_prefix: Optional[str],
    check_plugins_blood_dev: bool,
    aarch64_sysroot: Optional[str] = None,
) -> tuple[int, dict[str, Any]]:
    max_glibc = parse_max_glibc(max_glibc_str)
    effective_sysroot = validate_aarch64_sysroot(arch, aarch64_sysroot)
    bundle_dir = bundle_dir.resolve()
    report_dir = report_dir.resolve()
    repo_root = repo_root.resolve()
    report_dir.mkdir(parents=True, exist_ok=True)
    bd_dir = report_dir / "blood-dev"
    bd_dir.mkdir(parents=True, exist_ok=True)

    target = BLOOD_DEV_TARGETS[arch]
    if not bundle_dir.is_dir():
        raise RuntimeError(f"bundle directory not found: {bundle_dir}")

    blood_dev_path = shutil.which(blood_dev) if os.sep not in blood_dev else (
        str(Path(blood_dev).resolve()) if Path(blood_dev).is_file() and os.access(blood_dev, os.X_OK) else None
    )
    if not blood_dev_path:
        raise RuntimeError(
            f"blood-dev CLI not found ({blood_dev!r}); refuse to skip release-check silently"
        )

    # 1. Real OpenSSL 3 runtime check.
    openssl_probe = probe_openssl3(arch=arch, prefix=openssl_prefix, require_dev=False)

    # 2. Plugin set & layout verification.
    plugin_set_name, expected_plugins = detect_plugin_set(bundle_dir, plugin_set_req)
    actual_plugins = sorted(
        p.name for p in (bundle_dir / "plugins").iterdir()
        if not p.is_symlink() and p.is_file() and p.name.endswith(".so")
    )
    layout_issues: list[str] = []
    if frozenset(actual_plugins) != expected_plugins:
        layout_issues.append(
            f"plugin set mismatch ({plugin_set_name}): "
            f"missing={sorted(expected_plugins - frozenset(actual_plugins))}, "
            f"extra={sorted(frozenset(actual_plugins) - expected_plugins)}"
        )

    forbidden_local = tuple(
        sorted({
            p for p in (str(repo_root), os.environ.get("HOME", ""), str(report_dir))
            if p and len(p) > 4 and p != "/"
        })
    )

    # 3. Inspect all three apps and every staged plugin ELF.
    app_reports: list[dict[str, Any]] = []
    app_by_name: dict[str, dict[str, Any]] = {}
    for app in REQUIRED_APPS:
        kind = "app_openssl" if app in OPENSSL_LINKED_APPS else "app_pure"
        rep = inspect_elf_artifact(
            bundle_dir / app,
            rel_name=app,
            kind=kind,
            expected_arch=arch,
            max_glibc=max_glibc,
            bundle_dir=bundle_dir,
            forbidden_local_paths=forbidden_local,
            openssl_prefix=openssl_prefix,
        )
        app_reports.append(rep)
        app_by_name[app] = rep

    plugin_reports: list[dict[str, Any]] = []
    for pname in actual_plugins:
        rep = inspect_elf_artifact(
            bundle_dir / "plugins" / pname,
            rel_name=f"plugins/{pname}",
            kind="plugin",
            expected_arch=arch,
            max_glibc=max_glibc,
            bundle_dir=bundle_dir,
            forbidden_local_paths=forbidden_local,
            openssl_prefix=openssl_prefix,
        )
        plugin_reports.append(rep)

    # 4. Run tools/plugin_guard.sh (host runtime exports + all plugins).
    plugin_guard_script = repo_root / "tools" / "plugin_guard.sh"
    plugin_guard_result: dict[str, Any] = {"ok": False}
    if not plugin_guard_script.is_file():
        plugin_guard_result = {"ok": False, "error": f"missing {plugin_guard_script}"}
    else:
        pg_argv = [
            require_tool("bash"),
            str(plugin_guard_script),
            str(bundle_dir / "xbeichen"),
            *[str(bundle_dir / "plugins" / p) for p in actual_plugins],
        ]
        pg_proc = run_cmd(pg_argv)
        plugin_guard_result = {
            "ok": pg_proc.returncode == 0,
            "exit_code": pg_proc.returncode,
            "output": (pg_proc.stdout + pg_proc.stderr).strip(),
        }

    # 5. Run real unmodified blood-dev release-check CLI (preserving raw output + exit code).
    blood_dev_targets: list[tuple[str, Path, bool]] = [
        (app, bundle_dir / app, app in OPENSSL_LINKED_APPS) for app in REQUIRED_APPS
    ]
    if check_plugins_blood_dev:
        for pname in actual_plugins:
            blood_dev_targets.append((f"plugins/{pname}", bundle_dir / "plugins" / pname, False))

    blood_dev_reports: list[dict[str, Any]] = []
    for name, bin_path, is_ossl in blood_dev_targets:
        safe_name = name.replace("/", "__")
        argv = [
            blood_dev_path,
            "release-check",
            "--strict",
            "--target",
            target,
            "--max-glibc",
            max_glibc_str,
        ]
        if effective_sysroot is not None:
            argv.extend(["--aarch64-sysroot", effective_sysroot])
        argv.append(str(bin_path))
        proc = run_cmd(argv, timeout=180)
        combined = proc.stdout + ("" if not proc.stderr else ("\n" if proc.stdout and not proc.stdout.endswith("\n") else "") + proc.stderr)
        stdout_file = bd_dir / f"{safe_name}.stdout"
        stderr_file = bd_dir / f"{safe_name}.stderr"
        log_file = bd_dir / f"{safe_name}.log"
        stdout_file.write_text(proc.stdout, encoding="utf-8")
        stderr_file.write_text(proc.stderr, encoding="utf-8")
        log_file.write_text(combined, encoding="utf-8")

        elf_rep = app_by_name.get(name)
        if elf_rep is None:
            elf_rep = next((p for p in plugin_reports if p["name"] == name), {})
        str_scan = elf_rep.get("strings", {})
        target_bin_paths = tuple(sorted({str(bin_path), str(bin_path.resolve())}, key=len, reverse=True))
        classified = classify_blood_dev_output(
            artifact_name=name,
            is_openssl_app=is_ossl,
            exit_code=proc.returncode,
            combined_output=combined,
            binary_mojang_users_hits=str_scan.get("mojang_users_hits", []),
            binary_unexpected_users_hits=str_scan.get("unexpected_users_hits", []),
            binary_ossl_needed=elf_rep.get("openssl3_needed", []),
            target_bin_paths=target_bin_paths,
            binary_private_path_hits=str_scan.get("private_path_hits", []),
            binary_users_proof=str_scan.get("users_proof"),
            expected_target=target,
            max_glibc_str=max_glibc_str,
            aarch64_sysroot=effective_sysroot,
        )
        classified.update({
            "artifact": name,
            "argv": argv,
            "stdout_file": str(stdout_file),
            "stderr_file": str(stderr_file),
            "log_file": str(log_file),
        })
        blood_dev_reports.append(classified)

    # 6. Geyser policy check.
    geyser = check_geyser_policy(bundle_dir, repo_root)

    # 7. Compute disjoint verdicts honestly for both profiles.
    common_issues: list[str] = list(layout_issues)
    for rep in (*app_reports, *plugin_reports):
        common_issues.extend(rep.get("issues", []))
    if not plugin_guard_result["ok"]:
        common_issues.append(f"plugin_guard.sh failed: {plugin_guard_result.get('output') or plugin_guard_result.get('error')}")
    if not geyser["ok"]:
        common_issues.extend(geyser["issues"])
    unclassified_bd = [
        f"{bd['artifact']}: {line}"
        for bd in blood_dev_reports
        for line in bd.get("unclassified_failures", [])
    ]
    if unclassified_bd:
        common_issues.extend(unclassified_bd)

    verdicts = evaluate_profiles(
        profile=profile,
        common_issues=common_issues,
        openssl_probe_ok=bool(openssl_probe["ok"]),
        openssl_probe_issues=list(openssl_probe.get("issues", [])),
        app_reports=app_reports,
        plugin_reports=plugin_reports,
        blood_dev_reports=blood_dev_reports,
    )
    exit_code = verdicts["exit_code"]
    strict_blockers = collect_strict_blockers(
        repo_root=repo_root,
        openssl_probe=openssl_probe,
        app_reports=app_reports,
        blood_dev_reports=blood_dev_reports,
        strict_ok=verdicts["strict_ok"],
    )
    info_categories = {"informational_dlopen_surface", "informational_build_path_hygiene"}

    report: dict[str, Any] = {
        "schema": "beichenmc.portable-lab.v1",
        "bundle_dir": str(bundle_dir),
        "arch": arch,
        "blood_dev_target": target,
        "aarch64_sysroot": effective_sysroot,
        "max_glibc": max_glibc_str,
        "plugin_set": plugin_set_name,
        "plugin_count": len(actual_plugins),
        "requested_profile": profile,
        "exit_code": exit_code,
        "profiles": {
            "shared-openssl3": {
                "verdict": verdicts["shared_verdict"],
                "raw_blood_dev_all_zero": verdicts["all_bd_native_zero"],
                "issues": verdicts["shared_ossl_issues"],
            },
            "strict": {
                "verdict": verdicts["strict_verdict"],
                "raw_blood_dev_all_zero": verdicts["all_bd_native_zero"],
                "dynamic_openssl3_present": verdicts["any_dynamic_ossl"],
                "issues": verdicts["static_ossl_issues"],
                "blocker_count": len([b for b in strict_blockers if b["category"] not in info_categories]),
                "blockers": strict_blockers,
            },
        },
        "upstream_fix_notes": {
            "mojang_users_false_positive": {
                "repo_sources": [MOJANG_PROFILE_URL_SOURCE, MOJANG_PROFILE_PATH_SOURCE],
                "repo_scanners_case_sensitive": [
                    "tools/stage_release.sh:623 (/Users/)",
                    "tools/stage_release.ps1:599 (/Users/)",
                    "tools/test_release_archive.py:490 (/Users/)",
                ],
                "blood_dev_source_in_repo": False,
                "recommended_upstream_fix": (
                    "In external blood-dev release-check, match /Users/ case-sensitively "
                    "for macOS home paths, or allowlist strictly lowercase "
                    "/users/profiles/minecraft/ only (never broad /users/ prefix)."
                ),
            },
            "release_check_plugin_coverage_gap": (
                "tools/release_check_candidate.sh delegates to portable_lab.py verify: "
                "all 3 executables run ELF checks + blood-dev release-check, while plugins/*.so "
                "are inspected separately as ELF DSOs (never passed to blood-dev) plus plugin_guard.sh."
            ),
        },
        "openssl3_probe": openssl_probe,
        "plugin_guard": plugin_guard_result,
        "geyser_policy": geyser,
        "apps": app_reports,
        "plugins": plugin_reports,
        "blood_dev_release_check": blood_dev_reports,
    }

    report_path = report_dir / "report.json"
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    _print_human_summary(report, report_path)
    return exit_code, report


def _print_human_summary(report: dict[str, Any], report_path: Path) -> None:
    so = report["profiles"]["shared-openssl3"]
    st = report["profiles"]["strict"]
    print(f"=== BeichenMC Portable Lab Report ({report['arch']}, max-glibc={report['max_glibc']}, plugins={report['plugin_set']}:{report['plugin_count']}) ===")
    raw_note = "all raw rc=0" if so["raw_blood_dev_all_zero"] else "raw blood-dev release-check had nonzero rc (preserved in blood-dev/*.log)"
    print(f"  Profile shared-openssl3 : {so['verdict']} ({raw_note})")
    print(f"  Profile strict          : {st['verdict']} (blockers={st['blocker_count']}, dynamic_openssl3={st['dynamic_openssl3_present']})")
    if so["verdict"] == "FAIL" and so["issues"]:
        print("  --- shared-openssl3 issues ---")
        for item in so["issues"]:
            print(f"    - {item}")
    if st["verdict"] != "PASS":
        print("  --- strict blockers (NOT suppressed) ---")
        for blk in st["blockers"]:
            print(f"    - [{blk['category']}] {blk['artifact']}: {blk['detail']}")
    print("  --- blood-dev raw results ---")
    for bd in report["blood_dev_release_check"]:
        print(
            f"    - {bd['artifact']}: raw_rc={bd['raw_exit_code']} status={bd['status']} "
            f"(shared_ossl={len(bd['classified_shared_openssl3'])}, "
            f"mojang_users_fp={len(bd['classified_mojang_users_fp'])}, "
            f"footers={len(bd.get('classified_summary_footers', []))}, "
            f"unclassified={len(bd['unclassified_failures'])}) -> {bd['log_file']}"
        )
    print(f"  JSON report: {report_path}")


# ---------------------------------------------------------------------------
# Pure stdlib unit tests invoked by `self-test`.
# ---------------------------------------------------------------------------

class PortableLabSelfTest(unittest.TestCase):
    def test_verneed_glibc_and_openssl_parsing(self) -> None:
        sample = """
Version needs section '.gnu.version_r' contains 2 entries:
 Addr: 0x0000000000001000  Offset: 0x001000  Link: 6 (.dynstr)
  0x0000: Version: 1  File: libc.so.6  Cnt: 3
  0x0010:   Name: GLIBC_2.2.5  Flags: none  Version: 2
  0x0020:   Name: GLIBC_2.34  Flags: none  Version: 3
  0x0030:   Name: GLIBC_2.38  Flags: none  Version: 4
  0x0040: Version: 1  File: libssl.so.3  Cnt: 1
  0x0050:   Name: OPENSSL_3.0.0  Flags: none  Version: 5
Version symbols section '.gnu.version' contains 10 entries:
  0x0000:   Name: GLIBC_2.99
"""
        parsed = parse_verneed_text(sample)
        self.assertEqual(parsed["glibc_max"], "2.38")
        self.assertEqual(parsed["glibc_max_tuple"], [2, 38, 0])
        self.assertFalse(parsed["glibc_private"])
        self.assertEqual(parsed["openssl_max"], "3.0")

    def test_verneed_detects_glibc_private(self) -> None:
        sample = "Version needs section '.gnu.version_r':\n  0x10:   Name: GLIBC_PRIVATE  Flags: none  Version: 9\n"
        self.assertTrue(parse_verneed_text(sample)["glibc_private"])

    def test_ldd_parser(self) -> None:
        sample = """
\tlinux-vdso.so.1 (0x00007ffc)
\tlibssl.so.3 => /lib/x86_64-linux-gnu/libssl.so.3 (0x00007f01)
\tlibfoo.so.1 => not found
\t/lib64/ld-linux-x86-64.so.2 (0x00007f02)
"""
        parsed = parse_ldd_output(sample)
        self.assertEqual(parsed["missing"], ["libfoo.so.1"])
        self.assertEqual(len(parsed["entries"]), 4)

    def test_users_classifier_allows_only_mojang_api_route(self) -> None:
        ok_cases = (
            "/users/profiles/minecraft/",
            "/users/profiles/minecraft/$name",
            "https://api.mojang.com/users/profiles/minecraft",
            "https://api.mojang.com/users/profiles/minecraft/Notch",
        )
        for s in ok_cases:
            with self.subTest(ok=s):
                res = classify_users_occurrences_in_line(s)
                self.assertTrue(res["has_users"])
                self.assertTrue(res["all_mojang_api"], res)

        bad_cases = (
            "/Users/alice/project",
            "/Users/profiles/minecraft/",
            "/users/alice/secret",
            "/users/profiles/minecraft/../../etc/passwd",
            "/users/profiles/minecraft/a/../../etc/passwd",
            "/users/profiles/minecraft/not_a_valid_long_username_segment",
            "/users/profiles/minecraft/ and /users/bob/",
            "/home/builder /users/profiles/minecraft/",
        )
        for s in bad_cases:
            with self.subTest(bad=s):
                res = classify_users_occurrences_in_line(s)
                self.assertFalse(res["all_mojang_api"], (s, res))

    def test_blood_dev_classifier_fail_closed(self) -> None:
        # Exact known Mojang API false positive + shared OpenSSL 3 on xbeichen_proxy.
        ok_res = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output=(
                "FAIL: dynamic library not portable: libssl.so.3\n"
                "FAIL: dynamic library not portable: libcrypto.so.3\n"
                "FAIL: private path pattern matched: /users/profiles/minecraft/\n"
            ),
            binary_mojang_users_hits=["/users/profiles/minecraft/"],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
        )
        self.assertEqual(ok_res["status"], "classified_blockers_only")
        self.assertEqual(len(ok_res["classified_shared_openssl3"]), 2)
        self.assertEqual(len(ok_res["classified_mojang_users_fp"]), 1)
        self.assertEqual(ok_res["unclassified_failures"], [])

        # OpenSSL 3 finding on pure-Blood xb_pregen must fail closed.
        pure_res = classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_openssl_app=False,
            exit_code=1,
            combined_output="FAIL: dynamic library not portable: libssl.so.3\n",
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=[],
        )
        self.assertEqual(pure_res["status"], "unclassified_failure")

        # Unknown /users/ path or glibc failure must fail closed.
        leak_res = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output="FAIL: private path pattern matched: /users/alice/\n",
            binary_mojang_users_hits=["/users/profiles/minecraft/"],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
        )
        self.assertEqual(leak_res["status"], "unclassified_failure")

        # Corroboration check: if binary has unexpected /users/ string, revoke Mojang FP allowance.
        uncorr_res = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output="FAIL: private path pattern matched: /users/profiles/minecraft/\n",
            binary_mojang_users_hits=["/users/profiles/minecraft/"],
            binary_unexpected_users_hits=["/users/private/file"],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
        )
        self.assertEqual(uncorr_res["status"], "unclassified_failure")

        # OpenSSL 1.1 or libmariadb must fail closed.
        bad_lib_res = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output="FAIL: dynamic library libssl.so.3 and libmariadb.so.3\n",
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
        )
        self.assertEqual(bad_lib_res["status"], "unclassified_failure")

        # Nonzero exit with empty output must fail closed.
        empty_res = classify_blood_dev_output(
            artifact_name="xbeichen",
            is_openssl_app=True,
            exit_code=1,
            combined_output="",
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
        )
        self.assertEqual(empty_res["status"], "unclassified_failure")

    def test_blood_dev_classifier_redacts_only_exact_target_bin_path(self) -> None:
        target_path = "".join(["/ho", "me/runner/bundle/xbeichen_proxy"])
        leaked_path = "".join(["/ho", "me/builder/src/main.c"])
        # Echoed target path on known Mojang API + OpenSSL 3 lines passes classification.
        ok_res = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output=(
                f"FAIL: {target_path}: dynamic library not portable: libssl.so.3\n"
                f"FAIL: {target_path}: private path pattern matched: /users/profiles/minecraft/\n"
                "release-check: failed (2 errors)\n"
            ),
            binary_mojang_users_hits=["/users/profiles/minecraft/"],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
            target_bin_paths=(target_path,),
        )
        self.assertEqual(ok_res["status"], "classified_blockers_only")
        self.assertEqual(len(ok_res["classified_shared_openssl3"]), 1)
        self.assertEqual(len(ok_res["classified_mojang_users_fp"]), 1)
        self.assertEqual(len(ok_res["classified_summary_footers"]), 1)
        self.assertEqual(ok_res["unclassified_failures"], [])

        # Real leaked build path must still fail closed even when target_bin_paths is set.
        leak_res = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output=(
                f"FAIL: {target_path}: private path pattern matched: {leaked_path}\n"
                "release-check: failed (1 error)\n"
            ),
            binary_mojang_users_hits=["/users/profiles/minecraft/"],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
            target_bin_paths=(target_path,),
        )
        self.assertEqual(leak_res["status"], "unclassified_failure")
        self.assertEqual(len(leak_res["unclassified_failures"]), 2)

        # Summary footer alone (no classified findings) must fail closed.
        footer_only = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output="release-check: failed (1 error)\n",
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
            target_bin_paths=(target_path,),
        )
        self.assertEqual(footer_only["status"], "unclassified_failure")
        self.assertEqual(footer_only["classified_summary_footers"], [])

        # Summary footer mentioning a real blocker keyword must fail closed.
        bad_footer = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output=(
                f"FAIL: {target_path}: dynamic library not portable: libssl.so.3\n"
                "release-check: failed (1 error, glibc exceeded)\n"
            ),
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
            target_bin_paths=(target_path,),
        )
        self.assertEqual(bad_footer["status"], "unclassified_failure")

    def test_profile_verdict_matrix(self) -> None:
        def make_apps(ossl_needed: list[str], static_detected: bool) -> list[dict[str, Any]]:
            return [
                {
                    "name": "xbeichen",
                    "kind": "app_openssl",
                    "openssl3_needed": list(ossl_needed),
                    "static_openssl3_evidence": {"detected": static_detected},
                },
                {
                    "name": "xbeichen_proxy",
                    "kind": "app_openssl",
                    "openssl3_needed": list(ossl_needed),
                    "static_openssl3_evidence": {"detected": static_detected},
                },
                {
                    "name": "xb_pregen",
                    "kind": "app_pure",
                    "openssl3_needed": [],
                    "static_openssl3_evidence": {"detected": False},
                },
            ]

        # 1. Shared OpenSSL 3: shared PASS (rc=0), strict/both HOLD (rc=10).
        shared_apps = make_apps(["libssl.so.3", "libcrypto.so.3"], False)
        bd_nonzero = [{"raw_exit_code": 1}]
        r_shared_only = evaluate_profiles(
            profile="shared-openssl3",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=shared_apps,
            plugin_reports=[],
            blood_dev_reports=bd_nonzero,
        )
        self.assertEqual(r_shared_only["exit_code"], EXIT_OK)
        self.assertEqual(r_shared_only["shared_verdict"], "PASS")
        self.assertEqual(r_shared_only["strict_verdict"], "HOLD")
        r_shared_both = evaluate_profiles(
            profile="both",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=shared_apps,
            plugin_reports=[],
            blood_dev_reports=bd_nonzero,
        )
        self.assertEqual(r_shared_both["exit_code"], EXIT_STRICT_HOLD)
        r_shared_strict = evaluate_profiles(
            profile="strict",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=shared_apps,
            plugin_reports=[],
            blood_dev_reports=bd_nonzero,
        )
        self.assertEqual(r_shared_strict["exit_code"], EXIT_STRICT_HOLD)

        # 2. Real static OpenSSL 3: strict/both PASS (rc=0), shared-openssl3 FAIL (rc=1).
        static_apps = make_apps([], True)
        bd_zero = [{"raw_exit_code": 0}]
        r_static_strict = evaluate_profiles(
            profile="strict",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=static_apps,
            plugin_reports=[],
            blood_dev_reports=bd_zero,
        )
        self.assertEqual(r_static_strict["exit_code"], EXIT_OK)
        self.assertEqual(r_static_strict["strict_verdict"], "PASS")
        self.assertEqual(r_static_strict["shared_verdict"], "N/A (static OpenSSL 3)")
        r_static_both = evaluate_profiles(
            profile="both",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=static_apps,
            plugin_reports=[],
            blood_dev_reports=bd_zero,
        )
        self.assertEqual(r_static_both["exit_code"], EXIT_OK)
        self.assertEqual(r_static_both["shared_verdict"], "N/A (static OpenSSL 3)")
        r_static_shared = evaluate_profiles(
            profile="shared-openssl3",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=static_apps,
            plugin_reports=[],
            blood_dev_reports=bd_zero,
        )
        self.assertEqual(r_static_shared["exit_code"], EXIT_FAIL)
        self.assertEqual(r_static_shared["shared_verdict"], "FAIL")

        # 3. Missing / stub OpenSSL 3: always FAIL (rc=1).
        stub_apps = make_apps([], False)
        for prof in ("shared-openssl3", "strict", "both"):
            with self.subTest(profile=prof):
                r_stub = evaluate_profiles(
                    profile=prof,
                    common_issues=[],
                    openssl_probe_ok=True,
                    openssl_probe_issues=[],
                    app_reports=stub_apps,
                    plugin_reports=[],
                    blood_dev_reports=bd_zero,
                )
                self.assertEqual(r_stub["exit_code"], EXIT_FAIL)
                self.assertEqual(r_stub["strict_verdict"], "FAIL")
                self.assertEqual(r_stub["shared_verdict"], "FAIL")

        # 4. Anti-stub evidence detector sanity.
        self.assertTrue(detect_static_openssl3_evidence("OpenSSL 3.0.13 30 Jan 2024\n", "")["detected"])
        self.assertTrue(
            detect_static_openssl3_evidence("", "0000 T SSL_CTX_new\n0000 T EVP_DigestInit_ex\n")["detected"]
        )
        self.assertFalse(detect_static_openssl3_evidence("fake tls stub\n", "0000 T SSL_CTX_new\n")["detected"])

        # 5. exit_code == 0 with non-pass status or unclassified failures fails both profiles.
        bad_zero = evaluate_profiles(
            profile="both",
            common_issues=[],
            openssl_probe_ok=True,
            openssl_probe_issues=[],
            app_reports=static_apps,
            plugin_reports=[],
            blood_dev_reports=[{"artifact": "xb_pregen", "raw_exit_code": 0, "status": "unclassified_failure", "unclassified_failures": ["SKIP xb_pregen [isa] skipped"]}],
        )
        self.assertEqual(bad_zero["exit_code"], EXIT_FAIL)
        self.assertEqual(bad_zero["shared_verdict"], "FAIL")
        self.assertEqual(bad_zero["strict_verdict"], "FAIL")

    def test_blood_dev_026_positive_footer_and_users_p_proof(self) -> None:
        strings_ok = "https://api.mojang.com/users/profiles/minecraft\n/users/profiles/minecraft/\n"
        raw_ok = b"\x00" + strings_ok.replace("\n", "\x00").encode("ascii") + b"\x00"
        proof_ok = build_binary_users_proof(raw_ok, strings_text=strings_ok)
        self.assertTrue(proof_ok["definitive_mojang_only"])
        self.assertEqual(proof_ok["raw_users_ci_count"], 2)
        self.assertEqual(proof_ok["raw_users_mojang_count"], 2)
        self.assertEqual(proof_ok["raw_users_unexpected_count"], 0)
        self.assertEqual(proof_ok["raw_users_utf16_count"], 0)
        self.assertEqual(proof_ok["raw_private_path_count"], 0)

        res_proxy = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output=(
                "FAIL  xbeichen_proxy [deps] DT_NEEDED names libssl.so.3, which is not a system library a portable asset may need\n"
                "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
                "ok    xbeichen_proxy [leak] no private reference in 0 text doc(s)\n"
                "ok    xbeichen_proxy [leak] docs name no unreleased tooling\n"
                "ok    xbeichen_proxy [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
                "blood-dev release-check: FAILED: 2 failing check(s), 0 skipped; do not upload\n"
            ),
            binary_mojang_users_hits=[
                "https://api.mojang.com/users/profiles/minecraft",
                "/users/profiles/minecraft/",
            ],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
            binary_private_path_hits=[],
            binary_users_proof=proof_ok,
        )
        self.assertEqual(res_proxy["status"], "classified_blockers_only")
        self.assertEqual(len(res_proxy["classified_ok_records"]), 3)
        self.assertEqual(len(res_proxy["classified_shared_openssl3"]), 1)
        self.assertEqual(len(res_proxy["classified_mojang_users_fp"]), 1)
        self.assertEqual(len(res_proxy["classified_summary_footers"]), 1)
        self.assertTrue(res_proxy["footer_validation"]["valid"])
        self.assertEqual(res_proxy["unclassified_failures"], [])

        # Missing binary_users_proof or 0-decoded ISA check fails closed.
        res_no_proof = classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_openssl_app=True,
            exit_code=1,
            combined_output=(
                "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
                "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
            ),
            binary_mojang_users_hits=["/users/profiles/minecraft/"],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=["libssl.so.3", "libcrypto.so.3"],
        )
        self.assertEqual(res_no_proof["status"], "unclassified_failure")

        res_zero_isa = classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_openssl_app=False,
            exit_code=0,
            combined_output="ok    xb_pregen [isa] zero AVX/VEX/BMI instructions (0 decoded)\n",
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=[],
        )
        self.assertEqual(res_zero_isa["status"], "unclassified_failure")

        res_pass_footer = classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_openssl_app=False,
            exit_code=0,
            combined_output=(
                "ok    xb_pregen [leak] no private reference in xb_pregen's strings\n"
                "blood-dev release-check: ok (0 failing check(s), 0 skipped)\n"
            ),
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=[],
        )
        self.assertEqual(res_pass_footer["status"], "pass")
        self.assertTrue(res_pass_footer["footer_validation"]["valid"])

        # _scan_strings_text records unexpected_users_hits even when private path pattern matches.
        upper_line = "".join(["/Us", "ers/pat/work"])
        scan = _scan_strings_text(upper_line + "\n", forbidden_local_paths=())
        self.assertEqual(scan["private_path_count"], 1)
        self.assertEqual(scan["unexpected_users_count"], 1)
        self.assertEqual(scan["unexpected_users_hits"], [upper_line])

    def test_blood_dev_026_ok_deps_and_asset_pass_footer(self) -> None:
        ok_deps = (
            "ok    xb_pregen [deps] 2 DT_NEEDED entr(y/ies) are the C runtime, "
            "libm/libdl/libpthread/librt or libgcc_s"
        )
        ok_footer = "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped"
        res_ok = classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_openssl_app=False,
            exit_code=0,
            combined_output=f"/synth/bin/xb_pregen  (xb_pregen, linux-x86_64-baseline, binary)\n{ok_deps}\n{ok_footer}\n",
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_ossl_needed=[],
            target_bin_paths=("/synth/bin/xb_pregen",),
        )
        self.assertEqual(res_ok["status"], "pass")
        self.assertEqual(res_ok["classified_ok_records"], [ok_deps])
        self.assertEqual(res_ok["classified_summary_footers"], [ok_footer])
        self.assertTrue(res_ok["footer_validation"]["valid"])
        self.assertEqual(res_ok["unclassified_failures"], [])

        bad_deps_cases = [
            ("wrong_art", 0, [], ok_deps.replace("xb_pregen", "xbeichen")),
            ("zero_count", 0, [], ok_deps.replace(" 2 ", " 0 ")),
            ("leading_zero", 0, [], ok_deps.replace(" 2 ", " 02 ")),
            ("extra_lib", 0, [], ok_deps + ", libssl.so.3"),
            ("uppercase_ok", 0, [], "OK" + ok_deps[2:]),
            ("novel_text", 0, [], "ok    xb_pregen [deps] all clean"),
            ("nonzero_exit", 1, [], ok_deps),
            ("ossl_conflict", 0, ["libcrypto.so.3"], ok_deps),
            ("duplicate", 0, [], f"{ok_deps}\n{ok_deps}"),
        ]
        for label, rc, ossl, body in bad_deps_cases:
            with self.subTest(deps_case=label):
                res = classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_openssl_app=False,
                    exit_code=rc,
                    combined_output=f"{body}\n{ok_footer}\n",
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_ossl_needed=ossl,
                )
                self.assertEqual(res["status"], "unclassified_failure")
                self.assertFalse(res["footer_validation"]["valid"])

        bad_footer_cases = [
            ("zero_assets", 0, f"{ok_deps}\nblood-dev release-check: ok: 0 asset(s), 0 check(s) skipped"),
            ("two_assets", 0, f"{ok_deps}\nblood-dev release-check: ok: 2 asset(s), 0 check(s) skipped"),
            ("leading_zero_assets", 0, f"{ok_deps}\nblood-dev release-check: ok: 01 asset(s), 0 check(s) skipped"),
            ("leading_zero_skip", 0, f"{ok_deps}\nblood-dev release-check: ok: 1 asset(s), 00 check(s) skipped"),
            ("nonzero_skip", 0, f"{ok_deps}\nblood-dev release-check: ok: 1 asset(s), 1 check(s) skipped"),
            ("wrong_case", 0, f"{ok_deps}\nblood-dev release-check: OK: 1 asset(s), 0 check(s) skipped"),
            ("missing_prefix", 0, f"{ok_deps}\nrelease-check: ok: 1 asset(s), 0 check(s) skipped"),
            ("nonzero_exit", 1, f"{ok_deps}\n{ok_footer}"),
            ("footer_only", 0, ok_footer),
            ("duplicate_footer", 0, f"{ok_deps}\n{ok_footer}\n{ok_footer}"),
            ("with_skip_line", 0, f"{ok_deps}\nSKIP  xb_pregen [cpu] skipped\n{ok_footer}"),
        ]
        for label, rc, out in bad_footer_cases:
            with self.subTest(footer_case=label):
                res = classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_openssl_app=False,
                    exit_code=rc,
                    combined_output=out + "\n",
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_ossl_needed=[],
                )
                self.assertEqual(res["status"], "unclassified_failure")
                self.assertFalse(res["footer_validation"]["valid"])


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Strict portable Linux profile probe, verifier, and classifier for BeichenMC."
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_probe = sub.add_parser("probe-openssl", help="Probe real OpenSSL 3 installation (fail loud if absent).")
    p_probe.add_argument("--arch", default=None, help="linux-x86_64 or linux-arm64 (default: host arch)")
    p_probe.add_argument("--openssl-prefix", default=None, help="Explicit OpenSSL 3 installation prefix")
    p_probe.add_argument("--require-dev", action="store_true", help="Require headers and .so link symlinks")
    p_probe.add_argument("--json-out", default=None, help="Write JSON probe result to path")

    p_ver = sub.add_parser("verify", help="Verify an extracted Linux release bundle.")
    p_ver.add_argument("--bundle", required=True, help="Path to extracted beichenmc-<ver>-linux-<arch> directory")
    p_ver.add_argument("--report-dir", required=True, help="Output directory for JSON report and raw blood-dev logs")
    p_ver.add_argument("--repo-root", default=str(DEFAULT_REPO_ROOT), help="BeichenMC repo root")
    p_ver.add_argument("--arch", default=None, help="linux-x86_64 or linux-arm64 (default: inferred from bundle or host)")
    p_ver.add_argument("--plugin-set", default="auto", choices=("auto", "full", "priority"))
    p_ver.add_argument("--max-glibc", default="2.38", help="Maximum allowed GLIBC_X.Y symbol version (default: 2.38)")
    p_ver.add_argument("--profile", default="both", choices=("shared-openssl3", "strict", "both"))
    p_ver.add_argument("--blood-dev", default="blood-dev", help="blood-dev CLI executable name or path")
    p_ver.add_argument("--openssl-prefix", default=None, help="Explicit real OpenSSL 3 prefix")
    p_ver.add_argument(
        "--aarch64-sysroot",
        default=None,
        help="Sysroot passed to blood-dev release-check on linux-arm64 (default: /; invalid on x86_64)",
    )
    p_ver.add_argument(
        "--check-plugins-with-blood-dev",
        action="store_true",
        help="Also invoke blood-dev release-check --strict on staged plugins/*.so",
    )

    sub.add_parser("self-test", help="Run stdlib unit tests for parsers and classifiers (no binary exec).")

    args = parser.parse_args(argv)
    try:
        if args.cmd == "self-test":
            suite = unittest.defaultTestLoader.loadTestsFromTestCase(PortableLabSelfTest)
            result = unittest.TextTestRunner(stream=sys.stdout, verbosity=2).run(suite)
            return EXIT_OK if result.wasSuccessful() else EXIT_FAIL

        if args.cmd == "probe-openssl":
            arch = canonical_arch(args.arch)
            res = probe_openssl3(arch=arch, prefix=args.openssl_prefix, require_dev=args.require_dev)
            payload = json.dumps(res, indent=2, sort_keys=True) + "\n"
            if args.json_out:
                out_p = Path(args.json_out).resolve()
                out_p.parent.mkdir(parents=True, exist_ok=True)
                out_p.write_text(payload, encoding="utf-8")
            print(payload, end="")
            return EXIT_OK if res["ok"] else EXIT_FAIL

        if args.cmd == "verify":
            bundle = Path(args.bundle)
            inferred_arch = args.arch
            if inferred_arch is None:
                bname = bundle.resolve().name
                if bname.endswith("-linux-x86_64"):
                    inferred_arch = "linux-x86_64"
                elif bname.endswith(("-linux-arm64", "-linux-aarch64")):
                    inferred_arch = "linux-arm64"
            arch = canonical_arch(inferred_arch)
            rc, _ = verify_bundle(
                bundle_dir=bundle,
                report_dir=Path(args.report_dir),
                repo_root=Path(args.repo_root),
                arch=arch,
                plugin_set_req=args.plugin_set,
                max_glibc_str=args.max_glibc,
                profile=args.profile,
                blood_dev=args.blood_dev,
                openssl_prefix=args.openssl_prefix,
                check_plugins_blood_dev=args.check_plugins_with_blood_dev,
                aarch64_sysroot=args.aarch64_sysroot,
            )
            return rc
    except ValueError as exc:
        sys.stderr.write(f"USAGE ERROR: {exc}\n")
        return EXIT_USAGE
    except RuntimeError as exc:
        sys.stderr.write(f"FAIL: {exc}\n")
        return EXIT_FAIL
    return EXIT_USAGE


if __name__ == "__main__":
    raise SystemExit(main())
