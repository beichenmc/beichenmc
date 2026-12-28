#!/usr/bin/env python3
"""Automated open-source pre-publish audit for BeichenMC.

Stdlib-only checks run against a git checkout (default: repo root containing this script):
  1. Git author & committer PII scan across every commit in `git log --all`
  2. Tracked file forbidden-string, internal IP, email PII & secret scan
  3. EULA, runtime asset, and secret-file hygiene (forbidden paths, server + proxy gates, ./tools/check-eula.sh)
  4. Copyleft / third-party framework code & license leak scan
  5. CRLF line-ending check for shell scripts (.sh) and GitHub Actions workflows (.github/workflows/*.yml)
  6. Broken internal relative markdown links across README.md and docs/*.md
  7. License & documentation completeness
  8. Java-only proxy integration, crypto boundary, FFI leaf/forwarder, and stale sibling dep audit
  9. Git remote inspection (flags embedded credentials)

Exits 0 on pass, 1 on any violation.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from typing import Iterable

ALLOWED_IDENTITIES = {
    "hensito701 <252198132+hensito701@users.noreply.github.com>",
    "BeichenMC Contributors <noreply@beichen.uhce.top>",  # Historical public Rust commits
}

REQUIRED_DOCS = (
    "LICENSE",
    "README.md",
    "CHANGELOG.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "docs/ARCHITECTURE.md",
    "docs/EULA_COMPLIANCE.md",
    "docs/PLUGIN_GUIDE.md",
    "docs/PROXY_SETUP.md",
)

# Allowed email local/domain patterns (public noreply identity & RFC 2606 example domains).
ALLOWED_EMAILS = {identity.split("<")[1].rstrip(">") for identity in ALLOWED_IDENTITIES}
ALLOWED_EMAIL_DOMAIN_SUFFIXES = (
    ".noreply.github.com",
    "@example.com",
    "@example.org",
    "@example.net",
    ".example",
)

# Docs where mentioning the optional separate GPLv3 bridge repo is permitted.
GPL_DOC_MENTION_PATHS = {
    "AGENTS.md",
    "README.md",
    "CHANGELOG.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
}

# Construct forbidden patterns dynamically so this auditor does not match its own definitions.
def _build_forbidden_rules() -> list[tuple[str, re.Pattern[str]]]:
    p_org = "".join(["es", "pec", "tral"])
    p_ts = "".join(["tail", "246", "705"])
    p_tsnet = "".join([".ts", ".net"])
    p_dw = "".join(["dev", "WIN"])
    p_dl = "".join(["dev", "LIN"])
    p_hosts = [
        "".join(["ov", "m1"]),
        "".join(["ov", "m2"]),
        "".join(["ov", "m3"]),
        "".join(["sp", "rk"]),
        "".join(["nv", "h1"]),
        "".join(["as", "p1"]),
    ]
    p_ref = "".join(["nur", "ture", "-uhc"])
    p_ghp = "".join(["gh", "p_"])
    p_ghpat = "".join(["git", "hub_pat_"])
    p_bearer = "".join(["Bea", "rer "])
    p_disc = "".join(["DIS", "CORD_TOKEN="])
    p_ptero = "".join(["PTE", "RODACTYL_"])
    p_priv = "".join(["BE", "GIN[A-Z0-9 ]*PRI", "VATE KEY"])

    rules: list[tuple[str, re.Pattern[str]]] = [
        ("internal-brand", re.compile(re.escape(p_org), re.IGNORECASE)),
        ("internal-tailnet", re.compile(re.escape(p_ts), re.IGNORECASE)),
        ("internal-tailnet-dns", re.compile(rf"{re.escape(p_tsnet)}\b", re.IGNORECASE)),
        ("internal-host-win", re.compile(re.escape(p_dw), re.IGNORECASE)),
        ("internal-host-lin", re.compile(re.escape(p_dl), re.IGNORECASE)),
        ("unlicensed-ref", re.compile(re.escape(p_ref), re.IGNORECASE)),
        ("github-token", re.compile(re.escape(p_ghp))),
        ("github-fine-pat", re.compile(re.escape(p_ghpat))),
        ("bearer-token", re.compile(rf"\b{re.escape(p_bearer)}(?:eyJ[A-Za-z0-9._-]{{10,}}|[A-Za-z0-9._~+/-]{{28,}}=*)")),
        ("discord-secret", re.compile(re.escape(p_disc))),
        ("panel-secret", re.compile(re.escape(p_ptero))),
        ("private-key-header", re.compile(p_priv)),
    ]
    for h in p_hosts:
        rules.append((f"internal-host-{h}", re.compile(rf"\b{re.escape(h)}\b", re.IGNORECASE)))
    return rules


def _build_gpl_leak_rules() -> list[tuple[str, re.Pattern[str]]]:
    # Build tokens dynamically so this auditor does not flag itself.
    p_spdx = "".join(["SPDX-License-Identifier:", r"\s*", r"(?:A|L)?GPL"])
    p_gnu_gpl = "".join(["GNU ", r"(?:General|Affero|Lesser)", " Public License"])
    p_lic_toml = "".join([r"license\s*=\s*\"", r"(?:A|L)?GPL"])
    p_pkg_imports = [
        ("gpl-paper-pkg", r"\b(?:package|import)\s+io\.papermc\b"),
        ("gpl-bukkit-pkg", r"\b(?:package|import)\s+org\.bukkit\b"),
        ("gpl-spigot-pkg", r"\b(?:package|import)\s+org\.spigotmc\b"),
        ("gpl-fabric-pkg", r"\b(?:package|import)\s+net\.fabricmc\b"),
        ("gpl-forge-pkg", r"\b(?:package|import)\s+net\.(?:minecraftforge|neoforged)\b"),
        ("gpl-mixin-pkg", r"\b(?:package|import)\s+org\.spongepowered\.asm\b"),
        ("gpl-bytebuddy-pkg", r"\b(?:package|import)\s+net\.bytebuddy\b"),
    ]
    rules: list[tuple[str, re.Pattern[str]]] = [
        ("gpl-spdx", re.compile(p_spdx, re.IGNORECASE)),
        ("gpl-header", re.compile(p_gnu_gpl, re.IGNORECASE)),
        ("gpl-manifest-license", re.compile(p_lic_toml, re.IGNORECASE)),
    ]
    for label, pat in p_pkg_imports:
        rules.append((label, re.compile(pat)))
    return rules


FORBIDDEN_RULES = _build_forbidden_rules()
GPL_LEAK_RULES = _build_gpl_leak_rules()
GPL_WORD_RE = re.compile(r"\b(?:A|L)?GPL(?:v?[23](?:\.0)?(?:-only|-or-later)?)?\b")
TAILSCALE_IP_RE = re.compile(r"\b100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}\b")
EMAIL_RE = re.compile(r"(?<![A-Za-z0-9._%+\-/:])([A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,})")

FORBIDDEN_PATH_COMPONENTS = {"vanilla-data", "en_us.json", "eula.txt", "server-icon.png", ".env"}
FORBIDDEN_SUFFIXES = (
    ".mca",
    ".mcr",
    ".mcc",
    ".nbt",
    ".jar",
    ".class",
    ".bin.zlib",
    ".ogg",
    ".key",
    ".pem",
    ".secret",
    ".p12",
    ".pfx",
    ".jks",
)

PROXY_PACKAGE_PREFIXES = (
    "pkg/xb_ossl/",
    "pkg/xb_proxy_addons/",
    "pkg/xb_via/",
    "pkg/xb_proxy_core/",
    "apps/xbeichen_proxy/",
)
PROXY_REQUIRED_MANIFESTS = tuple(f"{p}package.blood" for p in PROXY_PACKAGE_PREFIXES)
OSSL_LIBS = {
    "linux": {"ssl", "crypto"},
    "macos": {"ssl", "crypto"},
    "windows": {"libssl", "libcrypto", "ws2_32", "crypt32"},
}
PROXY_FORWARDER_MANIFESTS = (
    "pkg/xb_proxy_addons/package.blood",
    "pkg/xb_proxy_core/package.blood",
    "apps/xbeichen_proxy/package.blood",
)
UNAPPROVED_PROXY_CRYPTO_RE = re.compile(r'std\.crypto|pkg/tls|name\s*:\s*"(?:tls|jwt)(?:\.|")')
STALE_SIBLING_REPO_RE = re.compile(
    r"(?:\.\./(?:xbeichen|beichenmc)-proxy\b|github\.com/beichenmc/beichenmc-proxy\b|\bbeichenmc-proxy\b|\bxbeichen-proxy\b|\bxb_geyser\b|\bxb_bedrock_[a-z0-9_]*)",
    re.IGNORECASE,
)


@dataclass
class AuditResult:
    name: str
    passed: bool
    details: list[str]


def _run_git(repo: str, args: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", repo, *args],
        capture_output=True,
        text=True,
        check=False,
    )


def _tracked_files(repo: str) -> list[str]:
    proc = subprocess.run(
        ["git", "-C", repo, "ls-files", "-z"],
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(proc.stderr.decode("utf-8", errors="replace").strip() or "git ls-files failed")
    raw = proc.stdout.decode("utf-8", errors="surrogateescape")
    return [p for p in raw.split("\0") if p]


def _read_text_file(repo: str, rel: str) -> tuple[bytes | None, str | None]:
    full = os.path.join(repo, rel)
    if not os.path.isfile(full):
        return None, None
    try:
        with open(full, "rb") as fh:
            data = fh.read()
    except OSError as exc:
        return None, f"{rel}: unable to read ({exc})"
    return data, None


def _is_self_guard_line(relpath: str, line: str) -> bool:
    if relpath == "tools/check-eula.sh" and "git grep" in line:
        return True
    if relpath == "tools/pre_public_audit.py" and (
        "p_spdx" in line
        or "p_gnu_gpl" in line
        or "p_lic_toml" in line
        or "GPL_WORD_RE" in line
        or "GPL_DOC_MENTION_PATHS" in line
        or "optional separate" in line.lower()
        or "beichen-paper-bridge" in line
        or "gpl-" in line
        or "ALLOWED_EMAIL" in line
        or "ALLOWED_IDENTITY" in line
    ):
        return True
    return False


def _is_allowed_email(addr: str) -> bool:
    low = addr.lower()
    if low in ALLOWED_EMAILS:
        return True
    for suffix in ALLOWED_EMAIL_DOMAIN_SUFFIXES:
        if low.endswith(suffix):
            return True
    return False


def _is_allowed_gpl_doc_mention(relpath: str, line: str) -> bool:
    norm = relpath.replace("\\", "/")
    is_doc = norm in GPL_DOC_MENTION_PATHS or (norm.startswith("docs/") and norm.endswith(".md"))
    if not is_doc:
        return False
    low = line.lower()
    # Allow explicit docs prose describing the separate optional copyleft bridge repo or MIT policy.
    if (
        "beichen-paper-bridge" in low
        or "separate" in low
        or "optional" in low
        or "isolated" in low
        or "zero gpl" in low
        or "no gpl" in low
        or "non-gpl" in low
        or "clean-room" in low
        or "do not copy" in low
        or "mit" in low
    ):
        return True
    return False


def check_git_identities(repo: str) -> AuditResult:
    proc = _run_git(repo, ["log", "--all", "--format=%H%x1f%an%x1f%ae%x1f%cn%x1f%ce"])
    if proc.returncode != 0:
        return AuditResult("git-identities", False, [proc.stderr.strip() or "git log failed"])
    lines = [ln for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        return AuditResult("git-identities", False, ["no commits found in repository history"])
    violations: list[str] = []
    for ln in lines:
        parts = ln.split("\x1f")
        if len(parts) != 5:
            violations.append(f"unparseable commit line: {ln}")
            continue
        sha, an, ae, cn, ce = parts
        author = f"{an} <{ae}>"
        committer = f"{cn} <{ce}>"
        if author not in ALLOWED_IDENTITIES or committer not in ALLOWED_IDENTITIES:
            violations.append(f"{sha[:12]}: author={author!r} committer={committer!r}")
    if violations:
        return AuditResult("git-identities", False, violations)
    return AuditResult("git-identities", True, [f"{len(lines)} commits verified"])


def check_forbidden_strings(repo: str, files: Iterable[str]) -> AuditResult:
    violations: list[str] = []
    scanned = 0
    for rel in files:
        data, err = _read_text_file(repo, rel)
        if err:
            violations.append(err)
            continue
        if data is None or b"\x00" in data:
            continue
        scanned += 1
        text = data.decode("utf-8", errors="replace")
        for lineno, line in enumerate(text.splitlines(), start=1):
            if _is_self_guard_line(rel, line):
                continue
            snippet = line.strip()
            if len(snippet) > 120:
                snippet = snippet[:117] + "..."
            for label, pat in FORBIDDEN_RULES:
                if pat.search(line):
                    violations.append(f"{rel}:{lineno}: [{label}] {snippet}")
            if TAILSCALE_IP_RE.search(line):
                violations.append(f"{rel}:{lineno}: [internal-tailscale-ip] {snippet}")
            # Skip URL userinfo like https://user:pass@host when matching email PII.
            for match in EMAIL_RE.finditer(line):
                addr = match.group(1)
                prefix = line[: match.start(1)]
                if "://" in prefix.split()[-1] if prefix.split() else False:
                    continue
                if not _is_allowed_email(addr):
                    violations.append(f"{rel}:{lineno}: [email-pii:{addr}] {snippet}")
    if violations:
        return AuditResult("forbidden-strings-and-pii", False, violations)
    return AuditResult("forbidden-strings-and-pii", True, [f"{scanned} text files scanned, 0 violations"])


def check_gpl_and_license_leaks(repo: str, files: Iterable[str]) -> AuditResult:
    violations: list[str] = []
    scanned = 0
    for rel in files:
        data, err = _read_text_file(repo, rel)
        if err:
            violations.append(err)
            continue
        if data is None or b"\x00" in data:
            continue
        scanned += 1
        text = data.decode("utf-8", errors="replace")
        for lineno, line in enumerate(text.splitlines(), start=1):
            if _is_self_guard_line(rel, line):
                continue
            snippet = line.strip()
            if len(snippet) > 120:
                snippet = snippet[:117] + "..."
            for label, pat in GPL_LEAK_RULES:
                if pat.search(line):
                    violations.append(f"{rel}:{lineno}: [{label}] {snippet}")
            if GPL_WORD_RE.search(line) and not _is_allowed_gpl_doc_mention(rel, line):
                violations.append(f"{rel}:{lineno}: [gpl-mention] {snippet}")
    if violations:
        return AuditResult("gpl-and-license-leaks", False, violations)
    return AuditResult("gpl-and-license-leaks", True, [f"{scanned} text files scanned, 0 leaks"])


def _is_forbidden_asset_path(relpath: str) -> bool:
    norm = relpath.replace("\\", "/").lower()
    parts = norm.split("/")
    for part in parts:
        if part in FORBIDDEN_PATH_COMPONENTS or part.startswith((".vanilla", ".env.")):
            return True
    return norm.endswith(FORBIDDEN_SUFFIXES)


def _strip_blood_comments(text: str) -> str:
    out: list[str] = []
    i = 0
    n = len(text)
    in_str = False
    while i < n:
        c = text[i]
        if in_str:
            out.append(c)
            if c == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
        elif c == '"':
            in_str = True
            out.append(c)
            i += 1
        elif c == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
        elif c == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                if text[i] == "\n":
                    out.append("\n")
                i += 1
            i += 2
        else:
            out.append(c)
            i += 1
    return "".join(out)


def _find_matching(text: str, start: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    i = start
    n = len(text)
    in_str = False
    while i < n:
        c = text[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c == open_ch:
            depth += 1
        elif c == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    raise ValueError(f"unmatched '{open_ch}' at offset {start}")


def _iter_top_level_fields(body: str):
    i = 0
    n = len(body)
    depth = 0
    in_str = False
    while i < n:
        c = body[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == '"':
            in_str = True
            i += 1
            continue
        if c in "{[(":
            depth += 1
            i += 1
            continue
        if c in "}])":
            depth -= 1
            if depth < 0:
                raise ValueError(f"unexpected closing '{c}' at offset {i}")
            i += 1
            continue
        if depth == 0 and (c.isalpha() or c == "_"):
            j = i
            while j < n and (body[j].isalnum() or body[j] == "_"):
                j += 1
            key = body[i:j]
            k = j
            while k < n and body[k].isspace():
                k += 1
            if k < n and body[k] == ":":
                yield key, k + 1
                i = k + 1
                continue
            i = j
            continue
        i += 1


def _parse_string_literal(text: str, pos: int) -> tuple[str, int]:
    while pos < len(text) and text[pos].isspace():
        pos += 1
    if pos >= len(text) or text[pos] != '"':
        raise ValueError(f"expected string literal at offset {pos}")
    end = pos + 1
    chars: list[str] = []
    while end < len(text):
        c = text[end]
        if c == "\\" and end + 1 < len(text):
            chars.append(text[end + 1])
            end += 2
            continue
        if c == '"':
            return "".join(chars), end + 1
        chars.append(c)
        end += 1
    raise ValueError(f"unterminated string literal at offset {pos}")


def _parse_string_list(body: str, pos: int) -> list[str]:
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if pos >= len(body) or body[pos] != "[":
        raise ValueError(f"expected '[' for string list at offset {pos}")
    end = _find_matching(body, pos, "[", "]")
    inner = body[pos + 1 : end]
    items: list[str] = []
    i = 0
    n = len(inner)
    while i < n:
        while i < n and (inner[i].isspace() or inner[i] == ","):
            i += 1
        if i >= n:
            break
        val, i = _parse_string_literal(inner, i)
        items.append(val)
    return items


def _parse_dep_list(body: str, pos: int) -> list[dict[str, object]]:
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if pos >= len(body) or body[pos] != "[":
        raise ValueError(f"expected '[' for deps list at offset {pos}")
    end = _find_matching(body, pos, "[", "]")
    inner = body[pos + 1 : end]
    deps: list[dict[str, object]] = []
    i = 0
    n = len(inner)
    while i < n:
        while i < n and (inner[i].isspace() or inner[i] == ","):
            i += 1
        if i >= n:
            break
        if not inner.startswith("Dep", i) or (i + 3 < n and (inner[i + 3].isalnum() or inner[i + 3] == "_")):
            raise ValueError(f"unexpected token in deps list near {inner[i:i+24]!r}")
        j = i + 3
        while j < n and inner[j].isspace():
            j += 1
        if j >= n or inner[j] != "{":
            raise ValueError(f"expected '{{' after Dep at offset {j}")
        dep_end = _find_matching(inner, j, "{", "}")
        dep_body = inner[j + 1 : dep_end]
        dep_name: str | None = None
        dep_allow_ffi = False
        for dk, dv in _iter_top_level_fields(dep_body):
            if dk == "name":
                dep_name, _ = _parse_string_literal(dep_body, dv)
            elif dk == "allow_ffi":
                s = dv
                while s < len(dep_body) and dep_body[s].isspace():
                    s += 1
                e = s
                while e < len(dep_body) and (dep_body[e].isalnum() or dep_body[e] == "_"):
                    e += 1
                tok = dep_body[s:e]
                if tok == "true":
                    dep_allow_ffi = True
                elif tok == "false":
                    dep_allow_ffi = False
                else:
                    raise ValueError(f"invalid allow_ffi value {tok!r}")
        if dep_name is None:
            raise ValueError("Dep block missing name")
        deps.append({"name": dep_name, "allow_ffi": dep_allow_ffi})
        i = dep_end + 1
    return deps


def _parse_manifest_summary(text: str) -> dict[str, object]:
    clean = _strip_blood_comments(text)
    m = re.search(r"\bPackage\s*\{", clean)
    if not m:
        raise ValueError("missing top-level Package block")
    brace_start = m.end() - 1
    brace_end = _find_matching(clean, brace_start, "{", "}")
    body = clean[brace_start + 1 : brace_end]

    name: str | None = None
    deps: list[dict[str, object]] = []
    test_deps: list[dict[str, object]] = []
    has_caps = False
    caps_raw = ""
    has_ffi = False
    ffi_has_own_surface = False
    ffi_symbols: list[str] = []
    ffi_links: dict[str, dict[str, list[str]]] = {}

    for key, val_pos in _iter_top_level_fields(body):
        if key == "name":
            name, _ = _parse_string_literal(body, val_pos)
        elif key == "deps":
            deps = _parse_dep_list(body, val_pos)
        elif key == "test_deps":
            test_deps = _parse_dep_list(body, val_pos)
        elif key == "caps":
            has_caps = True
            s = val_pos
            while s < len(body) and body[s].isspace():
                s += 1
            if s >= len(body) or body[s] != "[":
                raise ValueError("top-level caps must be a bracketed list")
            ce = _find_matching(body, s, "[", "]")
            caps_raw = body[s + 1 : ce].strip()
        elif key == "ffi":
            has_ffi = True
            s = val_pos
            while s < len(body) and body[s].isspace():
                s += 1
            if not body.startswith("Ffi", s) or (s + 3 < len(body) and (body[s + 3].isalnum() or body[s + 3] == "_")):
                raise ValueError("expected Ffi block")
            j = s + 3
            while j < len(body) and body[j].isspace():
                j += 1
            if j >= len(body) or body[j] != "{":
                raise ValueError("expected '{' after Ffi")
            fend = _find_matching(body, j, "{", "}")
            finner = body[j + 1 : fend]
            for fk, fv in _iter_top_level_fields(finner):
                ffi_has_own_surface = True
                if fk == "symbols":
                    ffi_symbols.extend(_parse_string_list(finner, fv))
                elif fk in ("linux", "macos", "windows") or finner[fv:].lstrip().startswith("Link"):
                    if fk in ffi_links:
                        raise ValueError(f"duplicate ffi.{fk}")
                    link = ffi_links[fk] = {}
                    ls = fv
                    while ls < len(finner) and finner[ls].isspace():
                        ls += 1
                    if not finner.startswith("Link", ls) or (ls + 4 < len(finner) and (finner[ls + 4].isalnum() or finner[ls + 4] == "_")):
                        raise ValueError(f"expected Link block for ffi.{fk}")
                    lb = ls + 4
                    while lb < len(finner) and finner[lb].isspace():
                        lb += 1
                    if lb >= len(finner) or finner[lb] != "{":
                        raise ValueError(f"expected '{{' after Link for ffi.{fk}")
                    lend = _find_matching(finner, lb, "{", "}")
                    linner = finner[lb + 1 : lend]
                    for lk, lv in _iter_top_level_fields(linner):
                        if lk in ("c_sources", "libs"):
                            if lk in link:
                                raise ValueError(f"duplicate ffi.{fk}.{lk}")
                            link[lk] = _parse_string_list(linner, lv)
    if not name:
        raise ValueError("Package block missing name")
    return {
        "name": name,
        "deps": deps,
        "test_deps": test_deps,
        "has_caps": has_caps,
        "caps_raw": caps_raw,
        "has_ffi": has_ffi,
        "ffi_has_own_surface": ffi_has_own_surface,
        "ffi_symbols": ffi_symbols,
        "ffi_links": ffi_links,
    }


def check_eula_and_assets(repo: str, files: list[str]) -> AuditResult:
    issues: list[str] = []
    for rel in files:
        if _is_forbidden_asset_path(rel):
            issues.append(f"forbidden asset or secret file tracked: {rel}")

    # Verify runtime eula.txt gate exists in apps/xbeichen or pkg/xb_server.
    gate_found = False
    # Verify runtime eula.txt gate exists in apps/xbeichen_proxy or pkg/xb_proxy_core.
    proxy_eula_tokens = {
        "eula.txt": False,
        "eula_accepted_file": False,
        "BEICHEN_ACCEPT_EULA": False,
        "--accept-eula": False,
    }
    for rel in files:
        if not rel.endswith(".blood"):
            continue
        is_server = rel.startswith("apps/xbeichen/") or rel.startswith("pkg/xb_server/")
        is_proxy = rel.startswith("apps/xbeichen_proxy/") or rel.startswith("pkg/xb_proxy_core/")
        if not (is_server or is_proxy):
            continue
        full = os.path.join(repo, rel)
        if not os.path.isfile(full):
            continue
        with open(full, "r", encoding="utf-8", errors="replace") as fh:
            content = fh.read()
        if is_server and "eula.txt" in content and "check_or_create_eula" in content:
            gate_found = True
        if is_proxy:
            for tok in proxy_eula_tokens:
                if tok in content:
                    proxy_eula_tokens[tok] = True
    if not gate_found:
        issues.append("runtime eula.txt gate (check_or_create_eula) not found in apps/xbeichen or pkg/xb_server")
    missing_proxy_tokens = [tok for tok, seen in proxy_eula_tokens.items() if not seen]
    if missing_proxy_tokens:
        issues.append(
            "proxy runtime EULA gate incomplete in apps/xbeichen_proxy or pkg/xb_proxy_core "
            f"(missing: {', '.join(missing_proxy_tokens)})"
        )

    # Run ./tools/check-eula.sh.
    check_script = os.path.join(repo, "tools", "check-eula.sh")
    if not os.path.isfile(check_script):
        issues.append("missing tools/check-eula.sh")
    else:
        proc = subprocess.run(
            ["bash", check_script],
            cwd=repo,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            msg = (proc.stdout + "\n" + proc.stderr).strip()
            issues.append(f"tools/check-eula.sh failed (rc={proc.returncode}): {msg}")

    if issues:
        return AuditResult("eula-and-assets", False, issues)
    return AuditResult("eula-and-assets", True, ["0 forbidden assets/secrets tracked, server + proxy EULA gates present, check-eula.sh passed"])


def check_proxy_integration(repo: str, files: list[str]) -> AuditResult:
    issues: list[str] = []
    tracked = {rel.replace("\\", "/") for rel in files}
    for req in PROXY_REQUIRED_MANIFESTS:
        if req not in tracked:
            issues.append(f"missing tracked proxy manifest: {req}")

    manifest_count = 0
    proxy_blood_count = 0
    wf_count = 0

    for rel in sorted(tracked):
        is_manifest = rel.endswith("/package.blood") or rel == "package.blood"
        is_proxy_blood = rel.startswith(PROXY_PACKAGE_PREFIXES) and rel.endswith(".blood")
        is_wf = rel.startswith(".github/workflows/") and rel.endswith((".yml", ".yaml"))
        if not (is_manifest or is_proxy_blood or is_wf):
            continue
        data, err = _read_text_file(repo, rel)
        if err:
            issues.append(err)
            continue
        if data is None:
            continue
        text = data.decode("utf-8", errors="replace")

        if is_wf:
            wf_count += 1
            for lineno, line in enumerate(text.splitlines(), start=1):
                m = STALE_SIBLING_REPO_RE.search(line)
                if m:
                    issues.append(f"{rel}:{lineno}: stale sibling repo/dependency reference '{m.group(0)}'")

        if is_proxy_blood:
            proxy_blood_count += 1
            for lineno, line in enumerate(text.splitlines(), start=1):
                if UNAPPROVED_PROXY_CRYPTO_RE.search(line):
                    snippet = line.strip()
                    if len(snippet) > 120:
                        snippet = snippet[:117] + "..."
                    issues.append(f"{rel}:{lineno}: [unapproved-proxy-crypto] {snippet}")

        if is_manifest:
            manifest_count += 1
            clean = _strip_blood_comments(text)
            for lineno, line in enumerate(clean.splitlines(), start=1):
                m = STALE_SIBLING_REPO_RE.search(line)
                if m:
                    issues.append(f"{rel}:{lineno}: stale sibling repo/dependency reference '{m.group(0)}'")
            try:
                info = _parse_manifest_summary(text)
            except ValueError as exc:
                issues.append(f"{rel}: manifest parse error ({exc})")
                continue
            all_deps = list(info["deps"]) + list(info["test_deps"])
            pkg_name = str(info["name"])
            if pkg_name == "xb_geyser" or pkg_name.startswith("xb_bedrock_"):
                issues.append(f"{rel}: retired sibling proxy package '{pkg_name}' is not allowed")
            for dep in all_deps:
                dname = str(dep["name"])
                if dname == "xb_geyser" or dname.startswith("xb_bedrock_"):
                    issues.append(f"{rel}: stale sibling proxy dependency '{dname}'")

            if rel == "pkg/xb_ossl/package.blood":
                if all_deps:
                    issues.append(f"{rel}: xb_ossl must remain a leaf package (zero deps)")
                if not info["has_ffi"]:
                    issues.append(f"{rel}: xb_ossl must declare its OpenSSL Ffi block")
                else:
                    syms = list(info["ffi_symbols"])
                    if not syms or not all(s.startswith("xb_") for s in syms):
                        issues.append(f"{rel}: xb_ossl ffi.symbols must be non-empty and start with 'xb_'")
                    if not info["ffi_links"]:
                        issues.append(f"{rel}: xb_ossl must declare a target Link block")
                    pkg_dir = os.path.dirname(os.path.join(repo, rel))
                    for target, link in info["ffi_links"].items():
                        field = f"{rel}: xb_ossl ffi.{target}"
                        libs = link.get("libs", [])
                        expected = OSSL_LIBS.get(target)
                        if expected is None:
                            issues.append(f"{field}: unsupported Link target")
                            continue
                        if set(libs) != expected:
                            issues.append(f"{field}.libs must be exactly {sorted(expected)} (got {libs})")
                        srcs = link.get("c_sources", [])
                        if not srcs or not all(s.replace("\\", "/").startswith("c_shim/") for s in srcs):
                            issues.append(f"{field}.c_sources must be non-empty and under c_shim/")
                        for src in srcs:
                            norm_src = src.replace("\\", "/")
                            if os.path.isabs(src) or ".." in norm_src.split("/"):
                                issues.append(f"{field}: unsafe c_source path '{src}'")
                            elif not os.path.isfile(os.path.join(pkg_dir, norm_src)):
                                issues.append(f"{field}: missing c_source '{src}'")
            elif rel == "pkg/xb_via/package.blood":
                if not info["has_caps"] or info["caps_raw"] != "":
                    issues.append(f"{rel}: xb_via must declare caps: []")
                if info["has_ffi"]:
                    issues.append(f"{rel}: xb_via must not declare ffi:")
                if any(bool(dep["allow_ffi"]) for dep in all_deps):
                    issues.append(f"{rel}: xb_via must not declare allow_ffi: true")
            elif rel in PROXY_FORWARDER_MANIFESTS:
                if info["has_ffi"] and info["ffi_has_own_surface"]:
                    issues.append(f"{rel}: proxy forwarder must declare empty Ffi {{}} with no own C/symbol surface")

    if issues:
        return AuditResult("proxy-integration-and-ffi", False, issues)
    return AuditResult(
        "proxy-integration-and-ffi",
        True,
        [f"{len(PROXY_REQUIRED_MANIFESTS)} proxy manifests, {manifest_count} manifests, {proxy_blood_count} proxy .blood files, {wf_count} workflows verified"],
    )


def check_crlf_line_endings(repo: str, files: Iterable[str]) -> AuditResult:
    violations: list[str] = []
    checked = 0
    for rel in files:
        norm = rel.replace("\\", "/")
        is_sh = norm.endswith(".sh")
        is_wf = norm.startswith(".github/workflows/") and norm.endswith((".yml", ".yaml"))
        if not (is_sh or is_wf):
            continue
        data, err = _read_text_file(repo, rel)
        if err:
            violations.append(err)
            continue
        if data is None:
            continue
        checked += 1
        if b"\r" in data:
            count = data.count(b"\r\n")
            violations.append(f"{rel}: contains CR/CRLF bytes (crlf_count={count})")
    if violations:
        return AuditResult("crlf-scripts-and-workflows", False, violations)
    return AuditResult("crlf-scripts-and-workflows", True, [f"{checked} shell/workflow files checked, all LF"])


def check_markdown_links(repo: str, files: Iterable[str]) -> AuditResult:
    link_re = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
    fence_re = re.compile(r"^\s*(```|~~~)")
    inline_code_re = re.compile(r"`[^`]*`")
    violations: list[str] = []
    checked_files = 0
    checked_links = 0

    for rel in sorted(files):
        norm = rel.replace("\\", "/")
        if not (norm in ("README.md", "CHANGELOG.md", "CONTRIBUTING.md", "SECURITY.md") or (norm.startswith("docs/") and norm.endswith(".md"))):
            continue
        data, err = _read_text_file(repo, rel)
        if err:
            violations.append(err)
            continue
        if data is None:
            continue
        checked_files += 1
        text = data.decode("utf-8", errors="replace")
        base_dir = os.path.dirname(os.path.join(repo, norm))
        in_fence = False
        for lineno, line in enumerate(text.splitlines(), start=1):
            if fence_re.match(line):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            cleaned = inline_code_re.sub("", line)
            for match in link_re.finditer(cleaned):
                raw_target = match.group(1).strip()
                if not raw_target or raw_target.startswith(("http://", "https://", "mailto:", "#")):
                    continue
                target_path = raw_target.split("#", 1)[0].split("?", 1)[0].strip()
                if not target_path:
                    continue
                # Strip optional markdown link title (e.g. `path "title"`).
                if " " in target_path:
                    target_path = target_path.split(" ", 1)[0].strip()
                checked_links += 1
                resolved = os.path.normpath(os.path.join(base_dir, target_path))
                if not os.path.exists(resolved):
                    rel_resolved = os.path.relpath(resolved, repo).replace("\\", "/")
                    violations.append(f"{norm}:{lineno}: broken link '{raw_target}' -> '{rel_resolved}'")

    if violations:
        return AuditResult("markdown-links", False, violations)
    return AuditResult("markdown-links", True, [f"{checked_files} docs scanned, {checked_links} relative links valid"])


def check_docs_and_license(repo: str) -> AuditResult:
    issues: list[str] = []
    for rel in REQUIRED_DOCS:
        full = os.path.join(repo, rel)
        if not os.path.isfile(full):
            issues.append(f"missing required file: {rel}")
            continue
        if os.path.getsize(full) == 0:
            issues.append(f"empty required file: {rel}")
            continue
        if rel == "LICENSE":
            with open(full, "r", encoding="utf-8", errors="replace") as fh:
                lic = fh.read()
            if "MIT License" not in lic:
                issues.append("LICENSE does not contain 'MIT License'")
    if issues:
        return AuditResult("docs-and-license", False, issues)
    return AuditResult("docs-and-license", True, [f"{len(REQUIRED_DOCS)} required files present and non-empty"])


def check_remotes(repo: str) -> AuditResult:
    proc = _run_git(repo, ["remote", "-v"])
    if proc.returncode != 0:
        return AuditResult("git-remotes", False, [proc.stderr.strip() or "git remote -v failed"])
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        return AuditResult("git-remotes", True, ["no remotes configured (local-only)"])
    issues: list[str] = []
    cred_re = re.compile(r"https?://[^/\s:@]+:[^/\s@]+@", re.IGNORECASE)
    for ln in lines:
        if cred_re.search(ln):
            issues.append(f"embedded credentials in remote URL: {ln}")
    if issues:
        return AuditResult("git-remotes", False, issues)
    return AuditResult("git-remotes", True, [f"remotes: {'; '.join(lines)}"])


def main() -> int:
    default_repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    parser = argparse.ArgumentParser(description="Pre-public open-source hygiene audit for BeichenMC.")
    parser.add_argument("--repo", default=default_repo, help="Path to git repository or worktree to audit")
    parser.add_argument(
        "--skip-git-identities",
        action="store_true",
        help="Skip strict single-author git log identity check (for external pull_request CI runs)",
    )
    args = parser.parse_args()

    repo = os.path.abspath(args.repo)
    if not os.path.isdir(repo):
        print(f"FAIL: repository path does not exist: {repo}", file=sys.stderr)
        return 1

    try:
        files = _tracked_files(repo)
    except RuntimeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1

    results = []
    if not args.skip_git_identities:
        results.append(check_git_identities(repo))
    results.extend([
        check_forbidden_strings(repo, files),
        check_gpl_and_license_leaks(repo, files),
        check_eula_and_assets(repo, files),
        check_proxy_integration(repo, files),
        check_crlf_line_endings(repo, files),
        check_markdown_links(repo, files),
        check_docs_and_license(repo),
        check_remotes(repo),
    ])

    overall_ok = True
    print(f"=== XBeichen Pre-Public Audit: {repo} ===")
    for res in results:
        tag = "PASS" if res.passed else "FAIL"
        print(f"[{tag}] {res.name}")
        for line in res.details:
            print(f"  - {line}")
        if not res.passed:
            overall_ok = False

    if overall_ok:
        print("RESULT: PASS (all open-source hygiene checks green)")
        return 0
    print("RESULT: FAIL (resolve all reported violations before publishing)")
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
