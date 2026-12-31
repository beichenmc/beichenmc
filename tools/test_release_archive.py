#!/usr/bin/env python3
"""Independent release archive and stage_release.sh contract verifier (stdlib-only).

Modes:
  python3 tools/test_release_archive.py --archive PATH [--sums PATH] [--stage-script PATH]
      Validate a real staged Linux release tarball and its SHA256SUMS, check
      exact contents/modes/links/naming/owners/format/hygiene, verify zero
      Mojang, native-Bedrock, build-path, or private material leakage, extract
      safely into a temporary directory, exercise packaged `./beichenmc --help`,
      `./beichenmc --backend --help`, and `./beichenmc --proxy --help` with an
      isolated caller working directory and no PATH fallback, and confirm
      `tools/stage_release.sh --skip-build` rejects an absent proxy binary.

  python3 tools/test_release_archive.py --self-test [--stage-script PATH]
      Run stdlib unittest negative-mutation checks on synthetic archives
      (without executing any synthetic binary) plus the actual
      `tools/stage_release.sh --skip-build` preflight rejection test.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import hmac
import io
import json
import os
import re
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
from typing import Iterable, Optional
import unittest
import zipfile

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(SCRIPT_DIR)
DEFAULT_STAGE_SCRIPT = os.path.join(REPO_ROOT, "tools", "stage_release.sh")

REQUIRED_ROOT_EXECS = frozenset(
    {
        "beichenmc",
        "beichenmc-geyser",
        "xbeichen",
        "xbeichen_proxy",
        "xb_pregen",
    }
)
NATIVE_ELF_EXECS = frozenset({"xbeichen", "xbeichen_proxy", "xb_pregen"})
SHELL_LAUNCHERS = frozenset({"beichenmc", "beichenmc-geyser"})

ELF_MACHINE_BY_ARCH: dict[str, int] = {
    "x86_64": 62,
    "amd64": 62,
    "arm64": 183,
    "aarch64": 183,
}

WINDOWS_BUNDLE_NAME_RE = re.compile(r"^beichenmc-[A-Za-z0-9._+-]+-windows-[A-Za-z0-9._-]+$")
WINDOWS_LAUNCHERS = frozenset(
    {
        "beichenmc.cmd",
        "beichenmc.ps1",
        "beichenmc-geyser.cmd",
        "beichenmc-geyser.ps1",
    }
)
WINDOWS_PE_EXES = frozenset({"xbeichen.exe", "xbeichen_proxy.exe", "xb_pregen.exe"})
WINDOWS_REQUIRED_ROOT_FILES = WINDOWS_LAUNCHERS | WINDOWS_PE_EXES
WINDOWS_HOST_EXPORT_RE = re.compile(r"^(_*blood_rt_|xb_hot_)")
WINDOWS_PLUGIN_REQUIRED_EXPORT = "xb_plugin_on_event"

PE_MACHINE_AMD64 = 0x8664
PE_OPT_MAGIC_PE32PLUS = 0x020B
PE_CHAR_EXECUTABLE_IMAGE = 0x0002
PE_CHAR_DLL = 0x2000
MAX_PE_SECTIONS = 96
MAX_PE_EXPORTS = 200_000
MAX_PE_EXPORT_NAME_BYTES = 512

REQUIRED_PLUGINS = frozenset(
    {
        "xb_perms.so",
        "xb_chat.so",
        "xb_chatcolor.so",
        "xb_anvilcolors.so",
        "xb_cmdhide.so",
        "xb_startcommands.so",
        "xb_sit.so",
        "xb_vanish.so",
        "xb_feather.so",
        "xb_voice.so",
        "xb_invwatch.so",
        "xb_invrollback.so",
        "xb_blocklog.so",
        "xb_builder.so",
        "xb_basics.so",
        "xb_teams.so",
        "xb_tab.so",
        "xb_worlds.so",
        "xb_npcs.so",
        "xb_menus.so",
        "xb_customcmd.so",
        "xb_combattag.so",
        "xb_regions.so",
        "xb_claims.so",
        "xb_holograms.so",
        "xb_graves.so",
        "xb_discordbridge.so",
    }
)
REQUIRED_PLUGIN_COUNT = 27
PRIORITY_PLUGINS = frozenset(
    {
        "xb_perms.so",
        "xb_cmdhide.so",
        "xb_vanish.so",
        "xb_invwatch.so",
        "xb_invrollback.so",
        "xb_blocklog.so",
        "xb_builder.so",
        "xb_voice.so",
        "xb_chat.so",
        "xb_chatcolor.so",
        "xb_anvilcolors.so",
        "xb_startcommands.so",
        "xb_feather.so",
        "xb_sit.so",
    }
)
PRIORITY_PLUGIN_COUNT = 14
PLUGIN_SETS: dict[str, tuple[frozenset[str], int]] = {
    "full": (REQUIRED_PLUGINS, REQUIRED_PLUGIN_COUNT),
    "priority": (PRIORITY_PLUGINS, PRIORITY_PLUGIN_COUNT),
}


def _resolve_plugin_set(plugin_set: str) -> tuple[frozenset[str], int]:
    entry = PLUGIN_SETS.get(plugin_set)
    if entry is None:
        raise ValueError(
            f"invalid plugin_set {plugin_set!r} (expected 'full' or 'priority')"
        )
    return entry


def _resolve_windows_plugin_set(plugin_set: str) -> tuple[frozenset[str], int]:
    so_plugins, count = _resolve_plugin_set(plugin_set)
    dll_plugins = frozenset(p[:-3] + ".dll" for p in so_plugins if p.endswith(".so"))
    return dll_plugins, count


def _expected_elf_machine_for_stem(archive_stem: str) -> Optional[int]:
    marker = "-linux-"
    idx = archive_stem.rfind(marker)
    if idx < 0:
        return None
    arch = archive_stem[idx + len(marker) :]
    return ELF_MACHINE_BY_ARCH.get(arch)


def _check_elf_header(head_bytes: bytes, expected_machine: Optional[int]) -> Optional[str]:
    if not head_bytes.startswith(b"\x7fELF"):
        return "expected ELF binary magic"
    if len(head_bytes) < 20:
        return "truncated ELF header (< 20 bytes)"
    ei_class = head_bytes[4]
    ei_data = head_bytes[5]
    if expected_machine is not None:
        if ei_class != 2:
            return f"expected ELF64 (EI_CLASS=2), got EI_CLASS={ei_class}"
        if ei_data != 1:
            return f"expected little-endian ELF (EI_DATA=1), got EI_DATA={ei_data}"
        e_machine = struct.unpack_from("<H", head_bytes, 18)[0]
        if e_machine != expected_machine:
            return f"ELF e_machine mismatch: expected {expected_machine}, got {e_machine}"
    return None


REQUIRED_DOCS = frozenset(
    {
        "LICENSE",
        "README.md",
        "CHANGELOG.md",
        "docs/PROXY_SETUP.md",
        "docs/EULA_COMPLIANCE.md",
        "docs/GEYSER.md",
    }
)
AWSLC_NOTICE_HEADER = "\n--- Third-Party Notice: AWS-LC (NOTICE.aws-lc) ---\n\n"
AWSLC_LICENSE_HEADER = "\n--- Third-Party License: AWS-LC (LICENSE.aws-lc) ---\n\n"
AWSLC_NOTICE_SHA256 = "f97c469fa666b51b3dae2e1530504a5ee73bbf47b980aa76746d26c271dd591d"
AWSLC_LICENSE_SHA256 = "8a363c35c80246c8d0274a99ac50d33fc7ffbdf93ad3743e65fab30a277f77c6"
AWSLC_WINDOWS_NOTICE_SHA256 = "189242987a9aa493747fa59f048457f2badb51ae1dfa84c9a7980eabb784c0c1"
AWSLC_WINDOWS_LICENSE_SHA256 = "d7abc14ed5b655bb850448e9f85de786611a9d7a44038768cef0d3af98c5a657"
AWSLC_LINUX_X64_SHA256 = "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
AWSLC_LINUX_ARM64_SHA256 = "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
OPTIONAL_ROOT_DOCS = frozenset({"CONTRIBUTING.md", "SECURITY.md"})
OPTIONAL_SUBDOCS = frozenset(
    {
        "docs/ARCHITECTURE.md",
        "docs/PLUGIN_GUIDE.md",
        "docs/MODDING_GUIDE.md",
    }
)
OPTIONAL_STANDARD_DOCS = OPTIONAL_ROOT_DOCS | OPTIONAL_SUBDOCS
ALLOWED_DIRS = frozenset({"", "plugins", "docs"})

VERIFIER_SCHEMA: dict[str, object] = {
    "schema": "beichenmc.release-archive-verifier.v2",
    "checksums": {
        "file": "SHA256SUMS",
        "format": "<64-hex-lowercase>  <basename>\\n",
        "line_endings": "LF",
        "entries_per_platform_archive": 1,
    },
    "plugin_sets": {
        "full": {"count": REQUIRED_PLUGIN_COUNT, "linux_ext": ".so", "windows_ext": ".dll"},
        "priority": {"count": PRIORITY_PLUGIN_COUNT, "linux_ext": ".so", "windows_ext": ".dll"},
    },
    "platforms": {
        "linux": {
            "archive_pattern": r"^beichenmc-[A-Za-z0-9._+-]+-linux-[A-Za-z0-9._-]+\.tar\.gz$",
            "canonical_arches": {
                "linux-x86_64": {"elf_class": 2, "elf_data": 1, "e_machine": 62},
                "linux-arm64": {"elf_class": 2, "elf_data": 1, "e_machine": 183},
                "linux-aarch64": {"elf_class": 2, "elf_data": 1, "e_machine": 183},
            },
            "root_files": sorted(REQUIRED_ROOT_EXECS),
            "plugin_dir": "plugins",
            "docs_required": sorted(REQUIRED_DOCS),
            "docs_optional": sorted(OPTIONAL_STANDARD_DOCS),
            "allowed_dirs": sorted(ALLOWED_DIRS),
            "controls": [
                "regular files and directories only (no symlinks, hardlinks, FIFOs, devices)",
                "uid/gid 0:0, root/empty owner names",
                "mode 0o755 on root executables and plugins/*.so; world-readable non-exec docs",
                "no absolute, './', '//', '..', backslash, colon, control-char, or duplicate paths",
                "no Mojang assets, native Bedrock artifacts, secrets, emails, copyleft, or build paths",
            ],
        },
        "windows": {
            "archive_pattern": r"^beichenmc-[A-Za-z0-9._+-]+-windows-[A-Za-z0-9._-]+\.zip$",
            "canonical_arches": {
                "windows-x86_64": {
                    "pe_format": "PE32+",
                    "optional_header_magic": "0x020B",
                    "machine": "0x8664",
                    "exe_characteristics_required": ["IMAGE_FILE_EXECUTABLE_IMAGE"],
                    "exe_characteristics_forbidden": ["IMAGE_FILE_DLL"],
                    "dll_characteristics_required": ["IMAGE_FILE_EXECUTABLE_IMAGE", "IMAGE_FILE_DLL"],
                }
            },
            "root_files": sorted(WINDOWS_REQUIRED_ROOT_FILES),
            "launcher_pairs": {
                "beichenmc": ["beichenmc.cmd", "beichenmc.ps1"],
                "beichenmc-geyser": ["beichenmc-geyser.cmd", "beichenmc-geyser.ps1"],
            },
            "pe_exports": {
                "xbeichen.exe": r"^(_*blood_rt_|xb_hot_)",
                "plugins/*.dll": "xb_plugin_on_event",
            },
            "plugin_dir": "plugins",
            "docs_required": sorted(REQUIRED_DOCS),
            "docs_optional": sorted(OPTIONAL_STANDARD_DOCS),
            "allowed_dirs": sorted(ALLOWED_DIRS),
            "controls": [
                "single top-level directory matching archive stem",
                "no absolute, './', '//', '..', backslash, colon, control-char, or duplicate paths",
                "case-insensitive duplicate member rejection",
                "no encrypted entries; compression restricted to STORED/DEFLATED",
                "no Unix symlink/special external_attr modes",
                "exact file parity with Linux (two launchers replaced by .cmd + .ps1 pairs; .exe/.dll binaries)",
                "no nested ZIP/JAR, ELF, Java class, or WASM magics inside Windows archive",
                "no Mojang assets, native Bedrock artifacts, secrets, emails, copyleft, or build paths",
            ],
        },
    },
}

ALLOWED_ROOT_UNAMES = frozenset({"", "0", "root"})
BUNDLE_NAME_RE = re.compile(r"^beichenmc-[A-Za-z0-9._+-]+-linux-[A-Za-z0-9._-]+$")
SAFE_SEGMENT_RE = re.compile(r"^[A-Za-z0-9._+-]+$")
SUMS_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^\r\n/\\]+)$")

LAUNCHER_BASH_SHEBANG_RE = re.compile(rb"^#!(?:/usr/bin/env bash|/bin/bash)(?:[ \t].*)?$")
GEYSER_SHEBANG_RE = re.compile(rb"^#!(?:/usr/bin/env (?:bash|sh)|/bin/(?:bash|sh))(?:[ \t].*)?$")

MAX_TOTAL_UNCOMPRESSED_BYTES = 2 * 1024 * 1024 * 1024
MAX_MEMBER_BYTES = 512 * 1024 * 1024
MAX_SUMS_BYTES = 65536
MAX_TEXT_SCAN_BYTES = 16 * 1024 * 1024
SCAN_CHUNK_BYTES = 1024 * 1024
SCAN_OVERLAP_BYTES = 4096

FORBIDDEN_PATH_COMPONENTS = frozenset(
    {
        "vanilla-data",
        "en_us.json",
        "eula.txt",
        "forwarding.secret",
        "server.toml",
        "proxy.toml",
        "velocity.toml",
        "server.properties",
        "config.yml",
        "bedrock",
        "via",
        "mappings.bin.zlib",
        "mappings.bin",
        "geyser",
        "floodgate",
        ".git",
        ".env",
        "world",
        "world_nether",
        "world_the_end",
        "region",
        "playerdata",
        "ops.json",
        "whitelist.json",
        "banned-players.json",
        "banned-ips.json",
        "usercache.json",
    }
)
FORBIDDEN_PATH_PREFIXES = (
    ".vanilla",
    ".env",
    "bedrock",
    "floodgate",
    "id_rsa",
    "id_ed25519",
    "forwarding",
)
FORBIDDEN_PATH_SUFFIXES = (
    ".jar",
    ".class",
    ".nbt",
    ".mca",
    ".mcr",
    ".mcc",
    ".zlib",
    ".wasm",
    ".wat",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".secret",
    ".env",
    ".toml",
    ".properties",
    ".yml",
    ".yaml",
)

ALLOWED_IDENTITIES = frozenset(
    {
        "hensito701 <252198132+hensito701@users.noreply.github.com>",
        "BeichenMC Contributors <noreply@beichen.uhce.top>",
    }
)
ALLOWED_EMAILS = frozenset(identity.split("<")[1].rstrip(">") for identity in ALLOWED_IDENTITIES)
ALLOWED_EMAIL_DOMAIN_SUFFIXES = (
    ".noreply.github.com",
    "@example.com",
    "@example.org",
    "@example.net",
    ".example",
)
COPYLEFT_DOC_ALLOW_PATHS = frozenset(
    {
        "README.md",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "SECURITY.md",
    }
)

SAFE_POSIX_UTILS = (
    "bash",
    "sh",
    "env",
    "dirname",
    "basename",
    "readlink",
    "realpath",
    "cat",
    "stat",
    "mktemp",
    "mkdir",
    "rm",
    "mv",
    "cp",
    "chmod",
    "tr",
    "sed",
    "awk",
    "grep",
    "head",
    "tail",
    "wc",
    "od",
    "cut",
    "sort",
    "date",
    "sleep",
    "id",
    "uname",
    "printf",
    "test",
    "true",
    "false",
)

LAUNCHER_HELP_REQUIRED_TOKENS = (
    "--standalone",
    "--backend",
    "--proxy",
    "--work-dir",
    "--vanilla-data",
    "--bind",
    "--port",
    "--backend-port",
    "--online-mode",
    "--config",
    "--proxy-config",
    "--accept-eula",
    "--check-config",
)
BACKEND_HELP_REQUIRED_TOKENS = ("--bind", "--port", "--work-dir")
PROXY_HELP_REQUIRED_TOKENS = ("--config", "--check-config")
DECOY_NAMES = ("xbeichen", "xbeichen_proxy", "beichenmc-proxy")


def _build_text_forbidden_rules() -> list[tuple[str, re.Pattern[str]]]:
    p_org = "".join(["es", "pec", "tral"])
    p_ts = "".join(["tail", "246", "705"])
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
        ("internal-host-win", re.compile(re.escape(p_dw), re.IGNORECASE)),
        ("internal-host-lin", re.compile(re.escape(p_dl), re.IGNORECASE)),
        ("unlicensed-ref", re.compile(re.escape(p_ref), re.IGNORECASE)),
        ("github-token", re.compile(re.escape(p_ghp))),
        ("github-fine-pat", re.compile(re.escape(p_ghpat))),
        (
            "bearer-token",
            re.compile(
                rf"\b{re.escape(p_bearer)}(?:eyJ[A-Za-z0-9._-]{{10,}}|[A-Za-z0-9._~+/-]{{28,}}=*)"
            ),
        ),
        ("discord-secret", re.compile(re.escape(p_disc))),
        ("panel-secret", re.compile(re.escape(p_ptero))),
        ("private-key-header", re.compile(p_priv)),
    ]
    for host in p_hosts:
        rules.append((f"internal-host-{host}", re.compile(rf"\b{re.escape(host)}\b", re.IGNORECASE)))
    return rules


def _build_binary_forbidden_rules() -> list[tuple[str, re.Pattern[bytes]]]:
    p_org = "".join(["es", "pec", "tral"]).encode("ascii")
    p_ts = "".join(["tail", "246", "705"]).encode("ascii")
    p_dw = "".join(["dev", "WIN"]).encode("ascii")
    p_dl = "".join(["dev", "LIN"]).encode("ascii")
    p_ref = "".join(["nur", "ture", "-uhc"]).encode("ascii")
    p_ghp = "".join(["gh", "p_"]).encode("ascii")
    p_ghpat = "".join(["git", "hub_pat_"]).encode("ascii")
    p_disc = "".join(["DIS", "CORD_TOKEN="]).encode("ascii")
    p_ptero = "".join(["PTE", "RODACTYL_"]).encode("ascii")
    p_priv = "".join(["BE", "GIN[A-Z0-9 ]*PRI", "VATE KEY"]).encode("ascii")

    return [
        ("internal-brand", re.compile(re.escape(p_org), re.IGNORECASE)),
        ("internal-tailnet", re.compile(re.escape(p_ts), re.IGNORECASE)),
        ("internal-host-win", re.compile(re.escape(p_dw), re.IGNORECASE)),
        ("internal-host-lin", re.compile(re.escape(p_dl), re.IGNORECASE)),
        ("unlicensed-ref", re.compile(re.escape(p_ref), re.IGNORECASE)),
        ("github-token", re.compile(re.escape(p_ghp) + rb"[A-Za-z0-9]{20,}")),
        ("github-fine-pat", re.compile(re.escape(p_ghpat))),
        ("discord-secret", re.compile(re.escape(p_disc))),
        ("panel-secret", re.compile(re.escape(p_ptero))),
        ("private-key-header", re.compile(p_priv)),
    ]


def _build_native_bedrock_rules() -> list[tuple[str, re.Pattern[bytes]]]:
    return [
        ("native-bedrock-pkg", re.compile(rb"xb_bedrock_(?:proto|raknet|nethernet)")),
        ("native-bedrock-geyser-pkg", re.compile(rb"xb_geyser(?:\.|_|::)")),
        ("native-bedrock-magic", re.compile(rb"BCBM(?:\x00\x01|\x01\x00)")),
    ]


def _build_copyleft_rules() -> tuple[list[tuple[str, re.Pattern[str]]], re.Pattern[str], str]:
    tok = "".join(["G", "PL"])
    p_spdx = "".join(["SPDX-License-Identifier:", r"\s*", "(?:A|L)?", tok])
    p_gnu = "".join(["GNU ", "(?:General|Affero|Lesser)", " Public License"])
    p_lic = "".join([r"license\s*=\s*\"", "(?:A|L)?", tok])
    rules: list[tuple[str, re.Pattern[str]]] = [
        ("copyleft-spdx", re.compile(p_spdx, re.IGNORECASE)),
        ("copyleft-header", re.compile(p_gnu, re.IGNORECASE)),
        ("copyleft-manifest-license", re.compile(p_lic, re.IGNORECASE)),
        ("java-paper-pkg", re.compile("".join([r"\b(?:package|import)\s+io\.paper", r"mc\b"]))),
        ("java-bukkit-pkg", re.compile("".join([r"\b(?:package|import)\s+org\.buk", r"kit\b"]))),
        ("java-spigot-pkg", re.compile("".join([r"\b(?:package|import)\s+org\.spig", r"otmc\b"]))),
        ("java-fabric-pkg", re.compile("".join([r"\b(?:package|import)\s+net\.fabr", r"icmc\b"]))),
        (
            "java-forge-pkg",
            re.compile("".join([r"\b(?:package|import)\s+net\.(?:minecraftfor", r"ge|neofor", r"ged)\b"])),
        ),
        (
            "java-mixin-pkg",
            re.compile("".join([r"\b(?:package|import)\s+org\.spongepowered\.a", r"sm\b"])),
        ),
        (
            "java-bytebuddy-pkg",
            re.compile("".join([r"\b(?:package|import)\s+net\.bytebud", r"dy\b"])),
        ),
    ]
    word_re = re.compile(rf"\b(?:A|L)?{tok}(?:v?[23](?:\.0)?(?:-only|-or-later)?)?\b")
    return rules, word_re, tok.lower()


TEXT_FORBIDDEN_RULES = _build_text_forbidden_rules()
BINARY_FORBIDDEN_RULES = _build_binary_forbidden_rules()
NATIVE_BEDROCK_RULES = _build_native_bedrock_rules()
COPYLEFT_RULES, COPYLEFT_WORD_RE, COPYLEFT_TOK_LOWER = _build_copyleft_rules()

TAILSCALE_IP_TEXT_RE = re.compile(r"\b100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}\b")
TAILSCALE_IP_BIN_RE = re.compile(rb"(?<![0-9.])100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}(?![0-9.])")
EMAIL_RE = re.compile(r"(?<![A-Za-z0-9._%+\-/:])([A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,})")

DEFAULT_BUILD_PATH_PATTERNS = (
    "".join(["/ho", "me/"]).encode("ascii"),
    "".join(["/Us", "ers/"]).encode("ascii"),
    "".join(["C:", "\\Us", "ers\\"]).encode("ascii"),
    "".join(["/mn", "t/e/"]).encode("ascii"),
    "".join(["/mn", "t/c/"]).encode("ascii"),
)


@dataclass
class VerificationReport:
    bundle_name: Optional[str]
    issues: list[str]

    @property
    def ok(self) -> bool:
        return not self.issues


def _is_allowed_email(addr: str) -> bool:
    low = addr.lower()
    if low in ALLOWED_EMAILS:
        return True
    return any(low.endswith(suffix) for suffix in ALLOWED_EMAIL_DOMAIN_SUFFIXES)


def _is_allowed_copyleft_doc_mention(rel: str, line: str) -> bool:
    is_doc = rel in COPYLEFT_DOC_ALLOW_PATHS or (rel.startswith("docs/") and rel.endswith(".md"))
    if not is_doc:
        return False
    low = line.lower()
    return (
        "beichen-paper-bridge" in low
        or "separate" in low
        or "optional" in low
        or "isolated" in low
        or f"zero {COPYLEFT_TOK_LOWER}" in low
        or f"no {COPYLEFT_TOK_LOWER}" in low
        or f"non-{COPYLEFT_TOK_LOWER}" in low
        or "clean-room" in low
        or "do not copy" in low
        or "mit" in low
    )


def _local_forbidden_path_bytes(extra_forbidden_paths: Iterable[str]) -> list[tuple[str, bytes]]:
    items: list[tuple[str, bytes]] = []
    seen: set[bytes] = set()

    def add(label: str, raw: bytes) -> None:
        if raw and raw not in seen:
            seen.add(raw)
            items.append((label, raw))

    if len(REPO_ROOT) > 4 and REPO_ROOT != "/":
        add("repo-root-path", REPO_ROOT.encode("utf-8", errors="ignore"))
    home = os.environ.get("HOME", "")
    if home.startswith("/") and home not in ("/", "/root") and len(home) > 4:
        add("home-env-path", home.encode("utf-8", errors="ignore"))
    for p in extra_forbidden_paths:
        if p and len(p) > 3:
            add("forbidden-local-path", p.encode("utf-8", errors="ignore"))
    return items


def _check_forbidden_rel_path(rel: str) -> Optional[str]:
    for part in rel.split("/"):
        low = part.lower()
        if low in FORBIDDEN_PATH_COMPONENTS:
            return f"forbidden Mojang/native/private path component in '{rel}'"
        for prefix in FORBIDDEN_PATH_PREFIXES:
            if low.startswith(prefix):
                return f"forbidden Mojang/native/private path prefix in '{rel}'"
        for suffix in FORBIDDEN_PATH_SUFFIXES:
            if low.endswith(suffix):
                return f"forbidden Mojang/native/private extension in '{rel}'"
    return None


def _sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(SCAN_CHUNK_BYTES)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def verify_sha256sums(archive_path: str, sums_path: Optional[str] = None) -> list[str]:
    issues: list[str] = []
    abs_archive = os.path.abspath(archive_path)
    archive_name = os.path.basename(abs_archive)

    try:
        st_arch = os.lstat(abs_archive)
    except OSError as exc:
        return [f"archive not accessible: {exc}"]
    if stat.S_ISLNK(st_arch.st_mode):
        return [f"archive must not be a symlink: {abs_archive}"]
    if not stat.S_ISREG(st_arch.st_mode):
        return [f"archive must be a regular file: {abs_archive}"]

    if sums_path is None:
        sums_path = os.path.join(os.path.dirname(abs_archive), "SHA256SUMS")
    abs_sums = os.path.abspath(sums_path)

    try:
        st_sums = os.lstat(abs_sums)
    except OSError as exc:
        return [f"SHA256SUMS missing or unreadable: {abs_sums} ({exc})"]
    if stat.S_ISLNK(st_sums.st_mode):
        return [f"SHA256SUMS must not be a symlink: {abs_sums}"]
    if not stat.S_ISREG(st_sums.st_mode):
        return [f"SHA256SUMS must be a regular file: {abs_sums}"]
    if st_sums.st_size <= 0 or st_sums.st_size > MAX_SUMS_BYTES:
        return [f"SHA256SUMS size out of bounds: {st_sums.st_size}"]

    with open(abs_sums, "rb") as fh:
        raw = fh.read()
    if b"\x00" in raw or b"\r" in raw:
        return ["SHA256SUMS must use LF line endings and contain no NUL bytes"]
    try:
        text = raw.decode("ascii")
    except UnicodeDecodeError as exc:
        return [f"SHA256SUMS is not valid ASCII: {exc}"]
    if not text.endswith("\n"):
        return ["SHA256SUMS must end with a newline"]

    entries: dict[str, str] = {}
    lines = text.splitlines()
    for lineno, line in enumerate(lines, start=1):
        match = SUMS_LINE_RE.match(line)
        if not match:
            issues.append(f"SHA256SUMS:{lineno}: malformed line (expected '<64-hex>  <filename>')")
            continue
        digest, fname = match.group(1), match.group(2)
        if fname in (".", "..") or fname.startswith("-"):
            issues.append(f"SHA256SUMS:{lineno}: unsafe filename '{fname}'")
            continue
        if fname in entries:
            issues.append(f"SHA256SUMS:{lineno}: duplicate entry for '{fname}'")
            continue
        entries[fname] = digest

    if issues:
        return issues
    if len(entries) != 1 or archive_name not in entries:
        return [
            f"SHA256SUMS must contain exactly one entry for '{archive_name}', got {sorted(entries)}"
        ]

    actual = _sha256_file(abs_archive)
    if not hmac.compare_digest(actual, entries[archive_name]):
        return [
            f"SHA256SUMS mismatch for '{archive_name}': expected {entries[archive_name]}, got {actual}"
        ]
    return []


def _record_issue(issues: list[str], seen: set[tuple[str, str]], key: str, rel: str, msg: str) -> None:
    token = (key, rel)
    if token not in seen:
        seen.add(token)
        issues.append(f"{rel}: {msg}")


def _scan_binary_window(
    rel: str,
    window: bytes,
    *,
    is_exec: bool,
    local_paths: list[tuple[str, bytes]],
    issues: list[str],
    seen: set[tuple[str, str]],
) -> None:
    for label, pat in BINARY_FORBIDDEN_RULES:
        if pat.search(window):
            _record_issue(issues, seen, f"bin:{label}", rel, f"forbidden private material [{label}]")
    if TAILSCALE_IP_BIN_RE.search(window):
        _record_issue(issues, seen, "bin:tailscale-ip", rel, "forbidden internal tailscale IP")
    if is_exec:
        for label, pat in NATIVE_BEDROCK_RULES:
            if pat.search(window):
                _record_issue(
                    issues,
                    seen,
                    f"bedrock:{label}",
                    rel,
                    f"forbidden native Bedrock artifact [{label}]",
                )
        for pat in DEFAULT_BUILD_PATH_PATTERNS:
            if pat in window:
                _record_issue(
                    issues,
                    seen,
                    f"path:{pat.decode('ascii', errors='replace')}",
                    rel,
                    f"leaked build/home path prefix '{pat.decode('ascii', errors='replace')}'",
                )
    for label, raw_path in local_paths:
        if raw_path in window:
            _record_issue(
                issues,
                seen,
                f"local:{label}",
                rel,
                f"leaked local path [{label}]",
            )


def _scan_text_content(
    rel: str,
    text: str,
    *,
    is_doc: bool,
    issues: list[str],
    seen: set[tuple[str, str]],
) -> None:
    for lineno, line in enumerate(text.splitlines(), start=1):
        for label, pat in TEXT_FORBIDDEN_RULES:
            if pat.search(line):
                _record_issue(
                    issues,
                    seen,
                    f"text:{label}",
                    rel,
                    f"line {lineno}: forbidden private material [{label}]",
                )
        if TAILSCALE_IP_TEXT_RE.search(line):
            _record_issue(
                issues,
                seen,
                "text:tailscale-ip",
                rel,
                f"line {lineno}: forbidden internal tailscale IP",
            )
        for match in EMAIL_RE.finditer(line):
            addr = match.group(1)
            prefix = line[: match.start(1)]
            words = prefix.split()
            if words and "://" in words[-1]:
                continue
            if not _is_allowed_email(addr):
                _record_issue(
                    issues,
                    seen,
                    f"email:{addr.lower()}",
                    rel,
                    f"line {lineno}: forbidden email PII '{addr}'",
                )
        for label, pat in COPYLEFT_RULES:
            if pat.search(line):
                _record_issue(
                    issues,
                    seen,
                    f"copyleft:{label}",
                    rel,
                    f"line {lineno}: forbidden copyleft/third-party leak [{label}]",
                )
        if COPYLEFT_WORD_RE.search(line) and not (is_doc and _is_allowed_copyleft_doc_mention(rel, line)):
            _record_issue(
                issues,
                seen,
                "copyleft:word",
                rel,
                f"line {lineno}: forbidden copyleft mention outside allowed doc prose",
            )


def _write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    written = 0
    while written < len(view):
        n = os.write(fd, view[written:])
        if n <= 0:
            raise OSError("short write during safe extraction")
        written += n


def _scan_license_text(
    text: str,
    *,
    require_awslc_notices: bool,
    windows: bool,
    issues: list[str],
    seen: set[tuple[str, str]],
) -> None:
    has_notice_hdr = AWSLC_NOTICE_HEADER in text
    has_license_hdr = AWSLC_LICENSE_HEADER in text
    if not has_notice_hdr and not has_license_hdr:
        if "MIT License" not in text:
            issues.append("LICENSE: missing 'MIT License' text")
        if require_awslc_notices:
            issues.append("LICENSE: missing appended AWS-LC NOTICE.aws-lc / LICENSE.aws-lc sections")
        _scan_text_content("LICENSE", text, is_doc=True, issues=issues, seen=seen)
        return

    if text.count(AWSLC_NOTICE_HEADER) != 1 or text.count(AWSLC_LICENSE_HEADER) != 1:
        issues.append("LICENSE: malformed AWS-LC notice/license section delimiters")
        _scan_text_content("LICENSE", text, is_doc=True, issues=issues, seen=seen)
        return

    idx_notice = text.index(AWSLC_NOTICE_HEADER)
    idx_license = text.index(AWSLC_LICENSE_HEADER)
    if idx_notice >= idx_license:
        issues.append("LICENSE: malformed AWS-LC notice/license section order")
        _scan_text_content("LICENSE", text, is_doc=True, issues=issues, seen=seen)
        return

    mit_part = text[:idx_notice]
    notice_part = text[idx_notice + len(AWSLC_NOTICE_HEADER) : idx_license]
    license_part = text[idx_license + len(AWSLC_LICENSE_HEADER) :]

    if "MIT License" not in mit_part:
        issues.append("LICENSE: missing 'MIT License' text")
    _scan_text_content("LICENSE", mit_part, is_doc=True, issues=issues, seen=seen)

    # The upstream ZIP uses CRLF, the Linux tarballs LF. Never normalize bytes
    # before deciding which license sections may bypass the project text scan.
    expected_notice = AWSLC_WINDOWS_NOTICE_SHA256 if windows else AWSLC_NOTICE_SHA256
    expected_license = AWSLC_WINDOWS_LICENSE_SHA256 if windows else AWSLC_LICENSE_SHA256
    if hashlib.sha256(notice_part.encode("utf-8")).hexdigest() != expected_notice:
        issues.append(
            "LICENSE: AWS-LC NOTICE.aws-lc content does not match pinned upstream SHA-256"
        )
        _scan_text_content("LICENSE", notice_part, is_doc=True, issues=issues, seen=seen)

    if hashlib.sha256(license_part.encode("utf-8")).hexdigest() != expected_license:
        issues.append(
            "LICENSE: AWS-LC LICENSE.aws-lc content does not match pinned upstream SHA-256"
        )
        _scan_text_content("LICENSE", license_part, is_doc=True, issues=issues, seen=seen)


def verify_archive(
    archive_path: str,
    *,
    sums_path: Optional[str] = None,
    extract_dir: Optional[str] = None,
    check_elf: bool = True,
    verify_sums: bool = True,
    extra_forbidden_paths: Iterable[str] = (),
    plugin_set: str = "full",
    require_awslc_notices: bool = False,
) -> VerificationReport:
    issues: list[str] = []
    seen_issues: set[tuple[str, str]] = set()
    try:
        expected_plugins, expected_plugin_count = _resolve_plugin_set(plugin_set)
    except ValueError as exc:
        return VerificationReport(None, [str(exc)])
    abs_archive = os.path.abspath(archive_path)
    basename = os.path.basename(abs_archive)

    if not basename.endswith(".tar.gz"):
        return VerificationReport(None, [f"archive filename must end with '.tar.gz': {basename}"])
    archive_stem = basename[: -len(".tar.gz")]
    if not BUNDLE_NAME_RE.match(archive_stem):
        issues.append(
            f"invalid archive name/prefix '{archive_stem}' (expected beichenmc-<ver>-linux-<arch>)"
        )

    try:
        st_arch = os.lstat(abs_archive)
    except OSError as exc:
        return VerificationReport(None, issues + [f"archive not accessible: {exc}"])
    if stat.S_ISLNK(st_arch.st_mode):
        return VerificationReport(None, issues + [f"archive must not be a symlink: {abs_archive}"])
    if not stat.S_ISREG(st_arch.st_mode):
        return VerificationReport(None, issues + [f"archive must be a regular file: {abs_archive}"])

    if verify_sums:
        issues.extend(verify_sha256sums(abs_archive, sums_path))

    with open(abs_archive, "rb") as fh:
        magic = fh.read(2)
    if magic != b"\x1f\x8b":
        issues.append("archive is not a valid gzip stream (missing 1f 8b header)")
        return VerificationReport(None, issues)

    try:
        tf = tarfile.open(abs_archive, mode="r:gz")
    except (tarfile.TarError, OSError) as exc:
        issues.append(f"failed to open tar.gz archive: {exc}")
        return VerificationReport(None, issues)

    local_paths = _local_forbidden_path_bytes(extra_forbidden_paths)
    bundle_name: Optional[str] = None

    with tf:
        try:
            members = tf.getmembers()
        except (tarfile.TarError, OSError) as exc:
            issues.append(f"failed to read tar members: {exc}")
            return VerificationReport(None, issues)

        if not members:
            issues.append("archive is empty")
            return VerificationReport(None, issues)

        seen_raw: set[str] = set()
        seen_norm: set[str] = set()
        top_dirs: set[str] = set()
        root_execs: dict[str, tuple[tarfile.TarInfo, int]] = {}
        plugin_files: dict[str, tuple[tarfile.TarInfo, int]] = {}
        doc_files: dict[str, tuple[tarfile.TarInfo, int]] = {}
        dir_entries: set[str] = set()
        total_bytes = 0

        for info in members:
            raw = info.name
            if not raw:
                issues.append("empty tar member name")
                continue
            if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in raw) or "\\" in raw:
                issues.append(f"unsafe characters in tar member name: {raw!r}")
                continue
            if raw in seen_raw:
                issues.append(f"duplicate tar member path: {raw}")
                continue
            seen_raw.add(raw)

            if raw.startswith("/"):
                issues.append(f"absolute tar member path forbidden: {raw}")
                continue
            if ":" in raw:
                issues.append(f"colon in tar member path forbidden: {raw}")
                continue
            if raw.startswith("./"):
                issues.append(f"leading './' prefix forbidden in tar member path: {raw}")
                continue
            if "//" in raw:
                issues.append(f"empty path segment '//' forbidden in tar member path: {raw}")
                continue

            if info.isdir():
                norm = raw.rstrip("/")
            else:
                if raw.endswith("/"):
                    issues.append(f"non-directory tar member ends with '/': {raw}")
                    continue
                norm = raw

            parts = norm.split("/")
            if any(p in ("", ".", "..") for p in parts):
                issues.append(f"unnormalized or traversal tar member path forbidden: {raw}")
                continue
            if any(not SAFE_SEGMENT_RE.match(p) for p in parts):
                issues.append(f"unsafe characters in path segment: {raw}")
                continue
            if norm in seen_norm:
                issues.append(f"duplicate normalized tar member path: {norm}")
                continue
            seen_norm.add(norm)

            top = parts[0]
            top_dirs.add(top)
            if not BUNDLE_NAME_RE.match(top):
                issues.append(f"invalid top-level prefix '{top}' in '{raw}'")
            elif top != archive_stem:
                issues.append(f"top-level prefix '{top}' does not match archive name '{archive_stem}'")

            if info.issym():
                issues.append(f"symlink forbidden in archive: {raw} -> {info.linkname}")
                continue
            if info.islnk():
                issues.append(f"hardlink forbidden in archive: {raw} -> {info.linkname}")
                continue
            if info.linkname:
                issues.append(f"non-empty linkname forbidden in archive: {raw} -> {info.linkname}")
                continue
            if not (info.isreg() or info.isdir()):
                issues.append(f"unsupported tar entry type ({info.type!r}) forbidden: {raw}")
                continue

            if info.uid != 0 or info.gid != 0:
                issues.append(f"non-zero uid/gid ({info.uid}:{info.gid}) forbidden: {raw}")
            if info.uname not in ALLOWED_ROOT_UNAMES or info.gname not in ALLOWED_ROOT_UNAMES:
                issues.append(f"non-root owner/group ({info.uname!r}:{info.gname!r}) forbidden: {raw}")

            mode = info.mode & 0o7777
            rel = "/".join(parts[1:])

            if rel:
                path_err = _check_forbidden_rel_path(rel)
                if path_err:
                    issues.append(path_err)

            if info.isdir():
                if (mode & 0o555) != 0o555 or (mode & 0o7002) != 0:
                    issues.append(f"unsafe directory permissions {oct(mode)} on '{raw}'")
                if rel not in ALLOWED_DIRS:
                    issues.append(f"unexpected directory in archive: {rel}")
                else:
                    dir_entries.add(rel)
                continue

            if info.size <= 0:
                issues.append(f"empty regular file forbidden: {rel}")
                continue
            if info.size > MAX_MEMBER_BYTES:
                issues.append(f"member exceeds size limit ({info.size} bytes): {rel}")
                continue
            total_bytes += info.size
            if total_bytes > MAX_TOTAL_UNCOMPRESSED_BYTES:
                issues.append("archive exceeds total uncompressed size ceiling")
                return VerificationReport(None, issues)

            if rel in REQUIRED_ROOT_EXECS:
                if mode != 0o755:
                    issues.append(f"executable '{rel}' must have mode 0o755, got {oct(mode)}")
                root_execs[rel] = (info, mode)
            elif len(parts) == 3 and parts[1] == "plugins":
                pname = parts[2]
                if pname not in expected_plugins:
                    issues.append(f"unexpected plugin in archive (plugin_set={plugin_set}): {rel}")
                else:
                    if mode != 0o755:
                        issues.append(f"plugin '{rel}' must have mode 0o755, got {oct(mode)}")
                    plugin_files[pname] = (info, mode)
            elif rel in REQUIRED_DOCS or rel in OPTIONAL_STANDARD_DOCS:
                if (mode & 0o444) != 0o444 or (mode & 0o7113) != 0:
                    issues.append(
                        f"doc '{rel}' must be world-readable and non-executable without special bits, got {oct(mode)}"
                    )
                doc_files[rel] = (info, mode)
            else:
                issues.append(f"unexpected file in archive: {rel}")

        if len(top_dirs) != 1:
            issues.append(f"archive must have exactly 1 top-level directory, got {sorted(top_dirs)}")
        else:
            bundle_name = next(iter(top_dirs))

        missing_execs = sorted(REQUIRED_ROOT_EXECS - set(root_execs))
        if missing_execs:
            issues.append(f"missing required root executables: {missing_execs}")

        missing_plugins = sorted(expected_plugins - set(plugin_files))
        if missing_plugins:
            issues.append(
                f"missing required plugins (plugin_set={plugin_set}, {len(plugin_files)}/{expected_plugin_count}): {missing_plugins}"
            )
        elif len(plugin_files) != expected_plugin_count:
            issues.append(
                f"expected {expected_plugin_count} plugins for plugin_set={plugin_set}, got {len(plugin_files)}"
            )

        missing_docs = sorted(REQUIRED_DOCS - set(doc_files))
        if missing_docs:
            issues.append(f"missing required docs/license: {missing_docs}")

        ordered_files: list[tuple[str, tarfile.TarInfo, int, bool, bool]] = []
        for rel, (info, mode) in sorted(root_execs.items()):
            ordered_files.append((rel, info, mode, True, False))
        for pname, (info, mode) in sorted(plugin_files.items()):
            ordered_files.append((f"plugins/{pname}", info, mode, True, False))
        for rel, (info, mode) in sorted(doc_files.items()):
            ordered_files.append((rel, info, mode, False, True))

        extract_root: Optional[str] = None
        if extract_dir is not None and not issues and bundle_name is not None:
            extract_root = os.path.join(extract_dir, bundle_name)
            os.mkdir(extract_root, 0o755)
            os.chmod(extract_root, 0o755)
            for sub in ("plugins", "docs"):
                sub_path = os.path.join(extract_root, sub)
                os.mkdir(sub_path, 0o755)
                os.chmod(sub_path, 0o755)

        nofollow = getattr(os, "O_NOFOLLOW", 0)
        for rel, info, mode, is_exec, is_doc in ordered_files:
            stream = tf.extractfile(info)
            if stream is None:
                issues.append(f"unable to extract regular file stream: {rel}")
                continue
            fd: Optional[int] = None
            try:
                if extract_root is not None:
                    dest = os.path.join(extract_root, *rel.split("/"))
                    fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow, 0o600)
                bytes_read = 0
                head = bytearray()
                tail = b""
                is_binary = False
                text_chunks: list[bytes] = []
                while True:
                    chunk = stream.read(SCAN_CHUNK_BYTES)
                    if not chunk:
                        break
                    if len(head) < 64:
                        head.extend(chunk[: 64 - len(head)])
                    if b"\x00" in chunk:
                        is_binary = True
                    window = tail + chunk
                    _scan_binary_window(
                        rel,
                        window,
                        is_exec=is_exec,
                        local_paths=local_paths,
                        issues=issues,
                        seen=seen_issues,
                    )
                    if fd is not None:
                        _write_all(fd, chunk)
                    bytes_read += len(chunk)
                    if not is_binary and bytes_read <= MAX_TEXT_SCAN_BYTES:
                        text_chunks.append(chunk)
                    tail = window[-SCAN_OVERLAP_BYTES:]
                if fd is not None:
                    os.fchmod(fd, mode)
            finally:
                stream.close()
                if fd is not None:
                    os.close(fd)

            if bytes_read != info.size:
                issues.append(f"{rel}: truncated read ({bytes_read} != {info.size})")
                continue

            head_bytes = bytes(head)
            if head_bytes.startswith((b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08")):
                issues.append(f"{rel}: forbidden ZIP/JAR archive magic detected")
            if head_bytes.startswith(b"\xca\xfe\xba\xbe"):
                issues.append(f"{rel}: forbidden Java class magic detected")
            if head_bytes.startswith(b"\x00asm"):
                issues.append(f"{rel}: forbidden WebAssembly module magic detected")

            if check_elf and (rel in NATIVE_ELF_EXECS or rel.startswith("plugins/")):
                expected_machine = _expected_elf_machine_for_stem(archive_stem)
                elf_err = _check_elf_header(head_bytes, expected_machine)
                if elf_err is not None:
                    issues.append(f"{rel}: {elf_err}")

            if rel in SHELL_LAUNCHERS:
                if is_binary:
                    issues.append(f"{rel}: launcher must be a text shell script")
                elif bytes_read <= MAX_TEXT_SCAN_BYTES:
                    data = b"".join(text_chunks)
                    if b"\r" in data:
                        issues.append(f"{rel}: launcher must use LF line endings (CR found)")
                    first_line = data.split(b"\n", 1)[0]
                    if rel == "beichenmc" and not LAUNCHER_BASH_SHEBANG_RE.match(first_line):
                        issues.append(
                            f"{rel}: launcher must start with a Bash shebang (got {first_line!r})"
                        )
                    if rel == "beichenmc-geyser" and not GEYSER_SHEBANG_RE.match(first_line):
                        issues.append(
                            f"{rel}: launcher must start with a Bash/POSIX shebang (got {first_line!r})"
                        )

            if not is_binary and bytes_read <= MAX_TEXT_SCAN_BYTES:
                data = b"".join(text_chunks)
                try:
                    text = data.decode("utf-8")
                except UnicodeDecodeError as exc:
                    issues.append(f"{rel}: invalid UTF-8 text: {exc}")
                    continue
                if rel == "LICENSE":
                    _scan_license_text(
                        text,
                        require_awslc_notices=require_awslc_notices,
                        windows=False,
                        issues=issues,
                        seen=seen_issues,
                    )
                else:
                    _scan_text_content(rel, text, is_doc=is_doc, issues=issues, seen=seen_issues)
            elif is_doc:
                issues.append(f"{rel}: documentation/license file must be plain UTF-8 text")

    return VerificationReport(bundle_name, issues)


def parse_pe_amd64(
    data: bytes,
    *,
    expect_dll: bool,
    file_label: str = "binary",
) -> tuple[set[str], list[str]]:
    """Strictly parse a PE32+ AMD64 EXE/DLL header and extract its named export table."""
    issues: list[str] = []
    exports: set[str] = set()
    size = len(data)
    if size < 64:
        return exports, [f"{file_label}: PE file too small ({size} bytes)"]
    if data[:2] != b"MZ":
        return exports, [f"{file_label}: missing DOS 'MZ' magic"]

    e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
    if e_lfanew < 0x40 or e_lfanew + 24 > size:
        return exports, [f"{file_label}: invalid PE header offset e_lfanew={e_lfanew:#x}"]
    if data[e_lfanew : e_lfanew + 4] != b"PE\x00\x00":
        return exports, [f"{file_label}: missing 'PE\\0\\0' signature"]

    coff_off = e_lfanew + 4
    machine, num_sections, _, _, _, size_of_opt_header, characteristics = struct.unpack_from(
        "<HHIIIHH", data, coff_off
    )
    if machine != PE_MACHINE_AMD64:
        issues.append(
            f"{file_label}: PE machine mismatch: expected AMD64 ({PE_MACHINE_AMD64:#x}), got {machine:#x}"
        )
    if not (1 <= num_sections <= MAX_PE_SECTIONS):
        return exports, issues + [f"{file_label}: invalid PE section count: {num_sections}"]
    if (characteristics & PE_CHAR_EXECUTABLE_IMAGE) == 0:
        issues.append(f"{file_label}: PE missing IMAGE_FILE_EXECUTABLE_IMAGE characteristic")
    is_dll = (characteristics & PE_CHAR_DLL) != 0
    if expect_dll and not is_dll:
        issues.append(f"{file_label}: expected PE DLL (IMAGE_FILE_DLL set), got EXE")
    if not expect_dll and is_dll:
        issues.append(f"{file_label}: expected PE EXE (IMAGE_FILE_DLL clear), got DLL")

    opt_off = coff_off + 20
    if size_of_opt_header < 120 or opt_off + size_of_opt_header > size:
        return exports, issues + [
            f"{file_label}: invalid PE optional header size ({size_of_opt_header})"
        ]
    opt_magic = struct.unpack_from("<H", data, opt_off)[0]
    if opt_magic != PE_OPT_MAGIC_PE32PLUS:
        issues.append(
            f"{file_label}: expected PE32+ optional header ({PE_OPT_MAGIC_PE32PLUS:#x}), got {opt_magic:#x}"
        )
        return exports, issues

    num_rva_and_sizes = struct.unpack_from("<I", data, opt_off + 108)[0]
    if num_rva_and_sizes < 1:
        return exports, issues

    export_rva, export_size = struct.unpack_from("<II", data, opt_off + 112)
    if export_rva == 0 or export_size < 40:
        return exports, issues

    sec_off = opt_off + size_of_opt_header
    if sec_off + num_sections * 40 > size:
        return exports, issues + [f"{file_label}: truncated PE section table"]

    sections: list[tuple[int, int, int, int]] = []
    for idx in range(num_sections):
        entry_off = sec_off + idx * 40
        virtual_size, virtual_addr, raw_size, raw_ptr = struct.unpack_from(
            "<IIII", data, entry_off + 8
        )
        if raw_size == 0:
            continue
        if raw_ptr + raw_size > size:
            issues.append(f"{file_label}: PE section {idx} extends past EOF")
            continue
        span = max(virtual_size, raw_size)
        sections.append((virtual_addr, span, raw_ptr, raw_size))

    def rva_to_offset(rva: int, needed: int = 1) -> Optional[int]:
        for va, span, raw_ptr, raw_size in sections:
            if va <= rva < va + span:
                delta = rva - va
                if delta + needed <= raw_size:
                    off = raw_ptr + delta
                    if off + needed <= size:
                        return off
        return None

    exp_off = rva_to_offset(export_rva, 40)
    if exp_off is None:
        return exports, issues + [f"{file_label}: export directory RVA {export_rva:#x} out of bounds"]

    num_names = struct.unpack_from("<I", data, exp_off + 24)[0]
    addr_of_names_rva = struct.unpack_from("<I", data, exp_off + 32)[0]
    if num_names > MAX_PE_EXPORTS:
        return exports, issues + [f"{file_label}: export name count exceeds limit ({num_names})"]
    if num_names == 0:
        return exports, issues

    names_off = rva_to_offset(addr_of_names_rva, num_names * 4)
    if names_off is None:
        return exports, issues + [
            f"{file_label}: export AddressOfNames RVA {addr_of_names_rva:#x} out of bounds"
        ]

    for i in range(num_names):
        name_rva = struct.unpack_from("<I", data, names_off + i * 4)[0]
        str_off = rva_to_offset(name_rva, 1)
        if str_off is None:
            issues.append(f"{file_label}: export name[{i}] RVA {name_rva:#x} out of bounds")
            continue
        end = data.find(b"\x00", str_off, min(size, str_off + MAX_PE_EXPORT_NAME_BYTES))
        if end < 0:
            issues.append(f"{file_label}: export name[{i}] unterminated or exceeds limit")
            continue
        raw_name = data[str_off:end]
        try:
            exports.add(raw_name.decode("ascii"))
        except UnicodeDecodeError:
            issues.append(f"{file_label}: export name[{i}] contains non-ASCII bytes")
    return exports, issues


def _iter_zip_unicode_path_names(extra: bytes) -> list[str]:
    """Return raw Info-ZIP Unicode Path (0x7075) names before zipfile sanitizes separators."""
    names: list[str] = []
    pos = 0
    total = len(extra)
    while pos + 4 <= total:
        header_id, field_len = struct.unpack_from("<HH", extra, pos)
        data_start = pos + 4
        data_end = data_start + field_len
        if data_end > total:
            break
        if header_id == 0x7075 and field_len >= 5:
            up_version = extra[data_start]
            if up_version == 1:
                try:
                    names.append(extra[data_start + 5 : data_end].decode("utf-8"))
                except UnicodeDecodeError:
                    names.append("\x00")
        pos = data_end
    return names


def _is_wsl_bash_stub(path: str) -> bool:
    norm = os.path.normcase(path).replace("/", "\\")
    return norm.endswith(
        (
            "\\windows\\system32\\bash.exe",
            "\\windows\\sysnative\\bash.exe",
            "\\microsoft\\windowsapps\\bash.exe",
            "\\system32\\bash.exe",
            "\\sysnative\\bash.exe",
            "\\windowsapps\\bash.exe",
        )
    )


def _bash_supports_v4(bash_exe: str) -> bool:
    try:
        proc = subprocess.run(
            [bash_exe, "-c", 'printf "%s\\n" "${BASH_VERSINFO[0]:-0}"'],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=10,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    if proc.returncode != 0:
        return False
    first = proc.stdout.strip().splitlines()
    return bool(first) and first[0].isdigit() and int(first[0]) >= 4


def _find_bash_executable() -> Optional[str]:
    if os.name != "nt":
        return shutil.which("bash")

    candidates: list[str] = []
    seen: set[str] = set()

    def add_candidate(path: Optional[str]) -> None:
        if not path:
            return
        norm = os.path.normcase(os.path.abspath(path))
        if norm in seen or _is_wsl_bash_stub(path):
            return
        seen.add(norm)
        if os.path.isfile(path):
            candidates.append(path)

    add_candidate(shutil.which("bash"))

    git_exe = shutil.which("git")
    if git_exe:
        git_dir = os.path.dirname(os.path.abspath(git_exe))
        for _ in range(2):
            git_root = os.path.dirname(git_dir)
            if git_root == git_dir:
                break
            add_candidate(os.path.join(git_root, "bin", "bash.exe"))
            add_candidate(os.path.join(git_root, "usr", "bin", "bash.exe"))
            git_dir = git_root

    for env_key, suffix in (
        ("ProgramFiles", "Git"),
        ("ProgramW6432", "Git"),
        ("ProgramFiles(x86)", "Git"),
        ("LOCALAPPDATA", os.path.join("Programs", "Git")),
    ):
        base = os.environ.get(env_key, "")
        if base:
            add_candidate(os.path.join(base, suffix, "bin", "bash.exe"))
            add_candidate(os.path.join(base, suffix, "usr", "bin", "bash.exe"))

    for cand in candidates:
        if _bash_supports_v4(cand):
            return cand
    return None


def _to_bash_path(bash_exe: str, path: str) -> str:
    if os.name != "nt":
        return path

    bash_dir = os.path.dirname(os.path.abspath(bash_exe))
    cygpath_candidates = [
        os.path.join(bash_dir, "cygpath.exe"),
        os.path.join(os.path.dirname(bash_dir), "usr", "bin", "cygpath.exe"),
        shutil.which("cygpath"),
    ]
    for cygpath in cygpath_candidates:
        if cygpath and os.path.isfile(cygpath):
            proc = subprocess.run(
                [cygpath, "-u", "--", path],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=10,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout.strip():
                return proc.stdout.strip()

    proc = subprocess.run(
        [bash_exe, "-c", 'cygpath -u -- "$1"', "_", path],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=10,
        check=False,
    )
    if proc.returncode != 0 or not proc.stdout.strip():
        raise RuntimeError(
            f"failed to convert Windows path {path!r} for Bash {bash_exe!r} "
            f"(rc={proc.returncode}, stderr={proc.stderr.strip()!r})"
        )
    return proc.stdout.strip()


def verify_zip_archive(
    archive_path: str,
    *,
    sums_path: Optional[str] = None,
    extract_dir: Optional[str] = None,
    check_pe: bool = True,
    verify_sums: bool = True,
    extra_forbidden_paths: Iterable[str] = (),
    plugin_set: str = "priority",
    require_awslc_notices: bool = False,
) -> VerificationReport:
    """Strictly verify a Windows release ZIP archive (PE32+ AMD64, exports, traversal, hygiene)."""
    issues: list[str] = []
    seen_issues: set[tuple[str, str]] = set()
    try:
        expected_plugins, expected_plugin_count = _resolve_windows_plugin_set(plugin_set)
    except ValueError as exc:
        return VerificationReport(None, [str(exc)])

    abs_archive = os.path.abspath(archive_path)
    basename = os.path.basename(abs_archive)
    if not basename.endswith(".zip"):
        return VerificationReport(None, [f"archive filename must end with '.zip': {basename}"])
    archive_stem = basename[: -len(".zip")]
    if not WINDOWS_BUNDLE_NAME_RE.match(archive_stem):
        issues.append(
            f"invalid Windows archive name/prefix '{archive_stem}' (expected beichenmc-<ver>-windows-<arch>)"
        )

    try:
        st_arch = os.lstat(abs_archive)
    except OSError as exc:
        return VerificationReport(None, issues + [f"archive not accessible: {exc}"])
    if stat.S_ISLNK(st_arch.st_mode):
        return VerificationReport(None, issues + [f"archive must not be a symlink: {abs_archive}"])
    if not stat.S_ISREG(st_arch.st_mode):
        return VerificationReport(None, issues + [f"archive must be a regular file: {abs_archive}"])

    if verify_sums:
        issues.extend(verify_sha256sums(abs_archive, sums_path))

    with open(abs_archive, "rb") as fh:
        magic = fh.read(4)
    if magic not in (b"PK\x03\x04", b"PK\x05\x06"):
        issues.append("archive is not a valid ZIP stream (missing PK magic)")
        return VerificationReport(None, issues)

    try:
        zf = zipfile.ZipFile(abs_archive, mode="r")
    except (zipfile.BadZipFile, OSError) as exc:
        issues.append(f"failed to open zip archive: {exc}")
        return VerificationReport(None, issues)

    local_paths = _local_forbidden_path_bytes(extra_forbidden_paths)
    bundle_name: Optional[str] = None

    with zf:
        infos = zf.infolist()
        if not infos:
            issues.append("archive is empty")
            return VerificationReport(None, issues)

        seen_raw: set[str] = set()
        seen_norm: set[str] = set()
        seen_lower: set[str] = set()
        top_dirs: set[str] = set()
        root_files: dict[str, zipfile.ZipInfo] = {}
        plugin_files: dict[str, zipfile.ZipInfo] = {}
        doc_files: dict[str, zipfile.ZipInfo] = {}
        total_bytes = 0

        for info in infos:
            raw = info.orig_filename if isinstance(info.orig_filename, str) else info.filename
            if not raw:
                issues.append("empty zip member name")
                continue
            extra_names = _iter_zip_unicode_path_names(info.extra)
            names_to_scan = [raw, info.filename, *extra_names]
            unsafe_name = next(
                (
                    cand
                    for cand in names_to_scan
                    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in cand) or "\\" in cand
                ),
                None,
            )
            if unsafe_name is not None:
                issues.append(f"unsafe characters in zip member name: {unsafe_name!r}")
                continue
            if raw in seen_raw:
                issues.append(f"duplicate zip member path: {raw}")
                continue
            seen_raw.add(raw)

            if raw.startswith("/"):
                issues.append(f"absolute zip member path forbidden: {raw}")
                continue
            if ":" in raw:
                issues.append(f"colon in zip member path forbidden: {raw}")
                continue
            if raw.startswith("./"):
                issues.append(f"leading './' prefix forbidden in zip member path: {raw}")
                continue
            if "//" in raw:
                issues.append(f"empty path segment '//' forbidden in zip member path: {raw}")
                continue

            if info.flag_bits & 0x1:
                issues.append(f"encrypted zip entry forbidden: {raw}")
                continue
            if info.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                issues.append(
                    f"unsupported zip compression method ({info.compress_type}) forbidden: {raw}"
                )
                continue

            unix_mode = (info.external_attr >> 16) & 0xFFFF
            if unix_mode != 0:
                ftype = stat.S_IFMT(unix_mode)
                if ftype == stat.S_IFLNK:
                    issues.append(f"symlink forbidden in zip archive: {raw}")
                    continue
                if ftype != 0 and ftype not in (stat.S_IFREG, stat.S_IFDIR):
                    issues.append(f"unsupported zip entry type ({oct(ftype)}) forbidden: {raw}")
                    continue

            is_dir = info.is_dir()
            if is_dir:
                norm = raw.rstrip("/")
            else:
                if raw.endswith("/"):
                    issues.append(f"non-directory zip member ends with '/': {raw}")
                    continue
                norm = raw

            parts = norm.split("/")
            if any(p in ("", ".", "..") for p in parts):
                issues.append(f"unnormalized or traversal zip member path forbidden: {raw}")
                continue
            if any(not SAFE_SEGMENT_RE.match(p) for p in parts):
                issues.append(f"unsafe characters in path segment: {raw}")
                continue
            if norm in seen_norm:
                issues.append(f"duplicate normalized zip member path: {norm}")
                continue
            seen_norm.add(norm)
            low_norm = norm.lower()
            if low_norm in seen_lower:
                issues.append(f"case-insensitive duplicate zip member path forbidden: {norm}")
                continue
            seen_lower.add(low_norm)

            top = parts[0]
            top_dirs.add(top)
            if not WINDOWS_BUNDLE_NAME_RE.match(top):
                issues.append(f"invalid top-level prefix '{top}' in '{raw}'")
            elif top != archive_stem:
                issues.append(f"top-level prefix '{top}' does not match archive name '{archive_stem}'")

            rel = "/".join(parts[1:])
            if rel:
                path_err = _check_forbidden_rel_path(rel)
                if path_err:
                    issues.append(path_err)

            if is_dir:
                if rel not in ALLOWED_DIRS:
                    issues.append(f"unexpected directory in archive: {rel}")
                continue

            if info.file_size <= 0:
                issues.append(f"empty regular file forbidden: {rel}")
                continue
            if info.file_size > MAX_MEMBER_BYTES:
                issues.append(f"member exceeds size limit ({info.file_size} bytes): {rel}")
                continue
            total_bytes += info.file_size
            if total_bytes > MAX_TOTAL_UNCOMPRESSED_BYTES:
                issues.append("archive exceeds total uncompressed size ceiling")
                return VerificationReport(None, issues)

            if rel in WINDOWS_REQUIRED_ROOT_FILES:
                root_files[rel] = info
            elif len(parts) == 3 and parts[1] == "plugins":
                pname = parts[2]
                if pname not in expected_plugins:
                    issues.append(f"unexpected plugin in archive (plugin_set={plugin_set}): {rel}")
                else:
                    plugin_files[pname] = info
            elif rel in REQUIRED_DOCS or rel in OPTIONAL_STANDARD_DOCS:
                doc_files[rel] = info
            else:
                issues.append(f"unexpected file in archive: {rel}")

        if len(top_dirs) != 1:
            issues.append(f"archive must have exactly 1 top-level directory, got {sorted(top_dirs)}")
        else:
            bundle_name = next(iter(top_dirs))

        missing_root = sorted(WINDOWS_REQUIRED_ROOT_FILES - set(root_files))
        if missing_root:
            issues.append(f"missing required Windows root files: {missing_root}")

        missing_plugins = sorted(expected_plugins - set(plugin_files))
        if missing_plugins:
            issues.append(
                f"missing required plugins (plugin_set={plugin_set}, {len(plugin_files)}/{expected_plugin_count}): {missing_plugins}"
            )
        elif len(plugin_files) != expected_plugin_count:
            issues.append(
                f"expected {expected_plugin_count} plugins for plugin_set={plugin_set}, got {len(plugin_files)}"
            )

        missing_docs = sorted(REQUIRED_DOCS - set(doc_files))
        if missing_docs:
            issues.append(f"missing required docs/license: {missing_docs}")

        ordered: list[tuple[str, zipfile.ZipInfo, bool, bool]] = []
        for rel, info in sorted(root_files.items()):
            ordered.append((rel, info, rel in WINDOWS_PE_EXES, False))
        for pname, info in sorted(plugin_files.items()):
            ordered.append((f"plugins/{pname}", info, True, False))
        for rel, info in sorted(doc_files.items()):
            ordered.append((rel, info, False, True))

        extract_root: Optional[str] = None
        extract_root_real: Optional[str] = None
        if extract_dir is not None and not issues and bundle_name is not None:
            extract_root = os.path.join(extract_dir, bundle_name)
            os.mkdir(extract_root, 0o755)
            extract_root_real = os.path.realpath(extract_root)
            for sub in ("plugins", "docs"):
                os.mkdir(os.path.join(extract_root, sub), 0o755)

        nofollow = getattr(os, "O_NOFOLLOW", 0)
        for rel, info, is_pe, is_doc in ordered:
            with zf.open(info, mode="r") as stream:
                data = stream.read(info.file_size + 1)
            if len(data) != info.file_size:
                issues.append(f"{rel}: zip member size mismatch ({len(data)} != {info.file_size})")
                continue

            head_bytes = data[:64]
            if head_bytes.startswith((b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08")):
                issues.append(f"{rel}: forbidden nested ZIP/JAR archive magic detected")
            if head_bytes.startswith(b"\xca\xfe\xba\xbe"):
                issues.append(f"{rel}: forbidden Java class magic detected")
            if head_bytes.startswith(b"\x00asm"):
                issues.append(f"{rel}: forbidden WebAssembly module magic detected")
            if head_bytes.startswith(b"\x7fELF"):
                issues.append(f"{rel}: forbidden ELF binary magic inside Windows archive")

            _scan_binary_window(
                rel,
                data,
                is_exec=is_pe,
                local_paths=local_paths,
                issues=issues,
                seen=seen_issues,
            )

            if check_pe and is_pe:
                expect_dll = rel.startswith("plugins/")
                exports, pe_issues = parse_pe_amd64(
                    data, expect_dll=expect_dll, file_label=rel
                )
                issues.extend(pe_issues)
                if not pe_issues:
                    if rel == "xbeichen.exe":
                        if not any(WINDOWS_HOST_EXPORT_RE.match(name) for name in exports):
                            issues.append(
                                f"{rel}: missing required host runtime export matching {WINDOWS_HOST_EXPORT_RE.pattern}"
                            )
                    elif expect_dll:
                        if WINDOWS_PLUGIN_REQUIRED_EXPORT not in exports:
                            issues.append(
                                f"{rel}: missing required plugin export '{WINDOWS_PLUGIN_REQUIRED_EXPORT}'"
                            )

            is_binary = b"\x00" in data
            if rel in WINDOWS_LAUNCHERS:
                if is_binary:
                    issues.append(f"{rel}: Windows launcher must be a text script")
            if not is_binary and len(data) <= MAX_TEXT_SCAN_BYTES:
                try:
                    text = data.decode("utf-8")
                except UnicodeDecodeError as exc:
                    issues.append(f"{rel}: invalid UTF-8 text: {exc}")
                else:
                    if rel == "LICENSE":
                        _scan_license_text(
                            text,
                            require_awslc_notices=require_awslc_notices,
                            windows=True,
                            issues=issues,
                            seen=seen_issues,
                        )
                    else:
                        _scan_text_content(rel, text, is_doc=is_doc, issues=issues, seen=seen_issues)
            elif is_doc:
                issues.append(f"{rel}: documentation/license file must be plain UTF-8 text")

            if extract_root is not None and extract_root_real is not None:
                dest = os.path.join(extract_root, *rel.split("/"))
                dest_parent_real = os.path.realpath(os.path.dirname(dest))
                if os.path.commonpath([extract_root_real, dest_parent_real]) != extract_root_real:
                    issues.append(f"{rel}: safe extraction refused path outside root")
                    continue
                fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow, 0o600)
                try:
                    _write_all(fd, data)
                finally:
                    os.close(fd)

    return VerificationReport(bundle_name, issues)


def _populate_safe_bin(safe_bin: str) -> list[str]:
    os.mkdir(safe_bin, 0o700)
    missing_core: list[str] = []
    for util in SAFE_POSIX_UTILS:
        for base in ("/usr/bin", "/bin"):
            cand = os.path.join(base, util)
            if os.path.isfile(cand) and os.access(cand, os.X_OK):
                os.symlink(cand, os.path.join(safe_bin, util))
                break
        else:
            if util in ("bash", "env"):
                missing_core.append(util)
    return missing_core


def _snapshot_tree(root: str) -> list[tuple[str, str, int, int, int]]:
    snap: list[tuple[str, str, int, int, int]] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        rel_dir = os.path.relpath(dirpath, root)
        st_dir = os.lstat(dirpath)
        snap.append((rel_dir, "d", 0, stat.S_IMODE(st_dir.st_mode), 0))
        for fname in filenames:
            full = os.path.join(dirpath, fname)
            rel_file = os.path.relpath(full, root)
            st = os.lstat(full)
            kind = "l" if stat.S_ISLNK(st.st_mode) else "f"
            snap.append((rel_file, kind, st.st_size, stat.S_IMODE(st.st_mode), st.st_mtime_ns))
    return snap


def _make_decoy_bin_dir(decoy_dir: str, names: Iterable[str]) -> None:
    os.mkdir(decoy_dir, 0o700)
    for name in names:
        path = os.path.join(decoy_dir, name)
        with open(path, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(f"#!/bin/sh\necho 'DECOY_EXECUTED:{name}' >&2\nexit 77\n")
        os.chmod(path, 0o755)


def run_packaged_cli_checks(bundle_dir: str) -> list[str]:
    issues: list[str] = []
    launcher = os.path.join(bundle_dir, "beichenmc")
    before_snap = _snapshot_tree(bundle_dir)

    with tempfile.TemporaryDirectory(prefix="beichen-cli-check-") as temp_root:
        caller_cwd = os.path.join(temp_root, "caller")
        empty_home = os.path.join(temp_root, "home")
        tmp_dir = os.path.join(temp_root, "tmp")
        safe_bin = os.path.join(temp_root, "safe-bin")
        decoy_dir = os.path.join(temp_root, "decoy-bin")

        os.mkdir(caller_cwd, 0o700)
        os.mkdir(empty_home, 0o700)
        os.mkdir(tmp_dir, 0o700)
        missing_core = _populate_safe_bin(safe_bin)
        if missing_core:
            return [f"host missing core utilities required for isolated CLI check: {missing_core}"]
        _make_decoy_bin_dir(decoy_dir, DECOY_NAMES)

        base_env = {
            "PATH": safe_bin,
            "HOME": empty_home,
            "TMPDIR": tmp_dir,
            "LC_ALL": "C",
            "LANG": "C",
        }
        outputs: dict[str, str] = {}

        for label, argv, required_tokens in (
            ("launcher-help", [launcher, "--help"], LAUNCHER_HELP_REQUIRED_TOKENS),
            ("backend-help", [launcher, "--backend", "--help"], BACKEND_HELP_REQUIRED_TOKENS),
            ("proxy-help", [launcher, "--proxy", "--help"], PROXY_HELP_REQUIRED_TOKENS),
        ):
            try:
                proc = subprocess.run(
                    argv,
                    cwd=caller_cwd,
                    env=base_env,
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    text=True,
                    timeout=15,
                    check=False,
                )
            except (OSError, subprocess.TimeoutExpired) as exc:
                issues.append(f"{label}: failed to execute {argv}: {exc}")
                continue
            if proc.returncode != 0:
                issues.append(
                    f"{label}: exited {proc.returncode} (stderr={proc.stderr.strip()!r}, stdout={proc.stdout.strip()!r})"
                )
                continue
            out = proc.stdout
            outputs[label] = out
            if not out.strip():
                issues.append(f"{label}: empty stdout")
                continue
            for token in required_tokens:
                if token not in out:
                    issues.append(f"{label}: stdout missing expected CLI option '{token}'")

        if "launcher-help" in outputs and "backend-help" in outputs:
            if outputs["backend-help"] == outputs["launcher-help"]:
                issues.append("backend-help output matched launcher-help (did not exec xbeichen)")
        if "launcher-help" in outputs and "proxy-help" in outputs:
            if outputs["proxy-help"] == outputs["launcher-help"]:
                issues.append("proxy-help output matched launcher-help (did not exec xbeichen_proxy)")
        if "backend-help" in outputs and "proxy-help" in outputs:
            if outputs["proxy-help"] == outputs["backend-help"]:
                issues.append("proxy-help output matched backend-help")

        if os.listdir(caller_cwd):
            issues.append(f"CLI --help created unexpected files in caller cwd: {sorted(os.listdir(caller_cwd))}")
        if os.listdir(empty_home):
            issues.append(f"CLI --help created unexpected files in HOME: {sorted(os.listdir(empty_home))}")

        # Verify zero PATH fallback when sibling binary is absent and decoys are on PATH.
        decoy_env = dict(base_env)
        decoy_env["PATH"] = f"{decoy_dir}:{safe_bin}"
        for role_flag, omitted in (("--backend", "xbeichen"), ("--proxy", "xbeichen_proxy")):
            alt_dir = os.path.join(temp_root, f"missing-{omitted}")
            os.mkdir(alt_dir, 0o755)
            for name in REQUIRED_ROOT_EXECS:
                if name == omitted:
                    continue
                src = os.path.join(bundle_dir, name)
                dst = os.path.join(alt_dir, name)
                if name == "beichenmc":
                    shutil.copy2(src, dst)
                else:
                    try:
                        os.link(src, dst)
                    except OSError:
                        shutil.copy2(src, dst)
            alt_launcher = os.path.join(alt_dir, "beichenmc")
            try:
                proc = subprocess.run(
                    [alt_launcher, role_flag, "--help"],
                    cwd=caller_cwd,
                    env=decoy_env,
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    text=True,
                    timeout=15,
                    check=False,
                )
            except (OSError, subprocess.TimeoutExpired) as exc:
                issues.append(f"no-path-fallback({omitted}): failed to run: {exc}")
                continue
            combined = proc.stdout + "\n" + proc.stderr
            if proc.returncode == 0:
                issues.append(f"no-path-fallback({omitted}): unexpectedly succeeded without sibling binary")
            if proc.returncode == 77 or "DECOY_EXECUTED:" in combined:
                issues.append(f"no-path-fallback({omitted}): launcher fell back to PATH decoy")
            if os.listdir(caller_cwd):
                issues.append(
                    f"no-path-fallback({omitted}): created unexpected files in caller cwd: {sorted(os.listdir(caller_cwd))}"
                )

    after_snap = _snapshot_tree(bundle_dir)
    if before_snap != after_snap:
        issues.append("CLI --help modified files inside extracted bundle directory")
    return issues


def _write_dummy_exec(path: str, payload: bytes) -> None:
    with open(path, "wb") as fh:
        fh.write(payload)
    os.chmod(path, 0o755)


def verify_stage_skip_build_preflight(stage_script: str = DEFAULT_STAGE_SCRIPT) -> list[str]:
    issues: list[str] = []
    if not os.path.isfile(stage_script):
        return [f"stage_release.sh not found: {stage_script}"]
    bash_exe = _find_bash_executable()
    if bash_exe is None:
        return ["no usable Bash 4+ executable found (WSL bash.exe stub is excluded on Windows)"]

    dummy_elf = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 56
    with tempfile.TemporaryDirectory(prefix="beichen-stage-preflight-") as temp_root:
        empty_home = os.path.join(temp_root, "home")
        tmp_dir = os.path.join(temp_root, "tmp")
        decoy_dir = os.path.join(temp_root, "decoy-proxy")
        bin_dir = os.path.join(temp_root, "bin")
        plugins_dir = os.path.join(bin_dir, "plugins")
        out_no_bindir = os.path.join(temp_root, "out-no-bindir")
        out_no_proxy = os.path.join(temp_root, "out-no-proxy")

        os.mkdir(empty_home, 0o700)
        os.mkdir(tmp_dir, 0o700)
        _make_decoy_bin_dir(decoy_dir, ("xbeichen_proxy",))
        os.makedirs(plugins_dir, mode=0o755)

        _write_dummy_exec(os.path.join(bin_dir, "xbeichen"), dummy_elf)
        _write_dummy_exec(os.path.join(bin_dir, "xb_pregen"), dummy_elf)
        for pname in sorted(REQUIRED_PLUGINS):
            _write_dummy_exec(os.path.join(plugins_dir, pname), dummy_elf)

        base_env = dict(os.environ)
        base_env["HOME"] = empty_home
        base_env["TMPDIR"] = tmp_dir
        base_env["LC_ALL"] = "C"
        existing_path = os.environ.get("PATH", "" if os.name == "nt" else "/usr/bin:/bin")
        base_env["PATH"] = f"{decoy_dir}{os.pathsep}{existing_path}" if existing_path else decoy_dir

        stage_script_arg = _to_bash_path(bash_exe, stage_script)
        bin_dir_arg = _to_bash_path(bash_exe, bin_dir)
        out_no_bindir_arg = _to_bash_path(bash_exe, out_no_bindir)
        out_no_proxy_arg = _to_bash_path(bash_exe, out_no_proxy)

        # Case 1: --skip-build without --bin-dir must fail closed.
        proc1 = subprocess.run(
            [
                bash_exe,
                stage_script_arg,
                "--version",
                "v0.0.0-preflight",
                "--arch",
                "linux-x86_64",
                "--skip-build",
                "--out",
                out_no_bindir_arg,
                "--no-strip",
            ],
            cwd=REPO_ROOT,
            env=base_env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
            check=False,
        )
        if proc1.returncode == 0:
            issues.append("stage_release.sh --skip-build without --bin-dir unexpectedly succeeded")
        if os.path.isdir(out_no_bindir):
            leaked = [
                f for f in os.listdir(out_no_bindir) if f.endswith(".tar.gz") or f == "SHA256SUMS"
            ]
            if leaked:
                issues.append(f"stage_release.sh --skip-build without --bin-dir emitted {leaked}")

        # Case 2: --skip-build with missing xbeichen_proxy in --bin-dir must fail closed.
        proc2 = subprocess.run(
            [
                bash_exe,
                stage_script_arg,
                "--version",
                "v0.0.0-preflight",
                "--arch",
                "linux-x86_64",
                "--skip-build",
                "--bin-dir",
                bin_dir_arg,
                "--out",
                out_no_proxy_arg,
                "--no-strip",
            ],
            cwd=REPO_ROOT,
            env=base_env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
            check=False,
        )
        combined = proc2.stdout + "\n" + proc2.stderr
        if proc2.returncode == 0:
            issues.append("stage_release.sh --skip-build with missing xbeichen_proxy unexpectedly succeeded")
        if "DECOY_EXECUTED:" in combined or proc2.returncode == 77:
            issues.append("stage_release.sh --skip-build executed PATH decoy xbeichen_proxy")
        if "xbeichen_proxy" not in combined.lower():
            issues.append(
                f"stage_release.sh --skip-build rejection did not mention xbeichen_proxy (rc={proc2.returncode}, output={combined.strip()!r})"
            )
        if os.path.isdir(out_no_proxy):
            leaked = [
                f for f in os.listdir(out_no_proxy) if f.endswith(".tar.gz") or f == "SHA256SUMS"
            ]
            if leaked:
                issues.append(f"stage_release.sh --skip-build with missing xbeichen_proxy emitted {leaked}")

    return issues


def run_full_archive_verification(
    archive_path: str,
    *,
    sums_path: Optional[str] = None,
    stage_script: str = DEFAULT_STAGE_SCRIPT,
    plugin_set: str = "full",
    require_awslc_notices: bool = False,
) -> list[str]:
    issues: list[str] = []
    with tempfile.TemporaryDirectory(prefix="beichen-archive-verify-") as temp_root:
        extract_dir = os.path.join(temp_root, "extract")
        os.mkdir(extract_dir, 0o700)
        report = verify_archive(
            archive_path,
            sums_path=sums_path,
            extract_dir=extract_dir,
            check_elf=True,
            verify_sums=True,
            plugin_set=plugin_set,
            require_awslc_notices=require_awslc_notices,
        )
        issues.extend(report.issues)
        if report.ok and report.bundle_name is not None:
            bundle_dir = os.path.join(extract_dir, report.bundle_name)
            issues.extend(run_packaged_cli_checks(bundle_dir))
    issues.extend(verify_stage_skip_build_preflight(stage_script))
    return issues


# ---------------------------------------------------------------------------
# Synthetic archive builder & negative-mutation unit tests (no binary exec)
# ---------------------------------------------------------------------------

DEFAULT_TEST_BUNDLE = "beichenmc-v1.0.0-alpha.1-linux-x86_64"
DEFAULT_TEST_ARM64_BUNDLE = "beichenmc-v1.0.0-alpha.1-linux-arm64"
DEFAULT_TEST_WINDOWS_BUNDLE = "beichenmc-v1.0.0-alpha.1-windows-x86_64"


def _make_dummy_elf(machine: int = 62, *, ei_class: int = 2, ei_data: int = 1, extra: bytes = b"") -> bytes:
    hdr = bytearray(64)
    hdr[0:4] = b"\x7fELF"
    hdr[4] = ei_class
    hdr[5] = ei_data
    hdr[6] = 1
    fmt = "<H" if ei_data == 1 else ">H"
    struct.pack_into(fmt, hdr, 16, 2)
    struct.pack_into(fmt, hdr, 18, machine)
    return bytes(hdr) + extra


def _make_dummy_pe_amd64(
    *,
    is_dll: bool = False,
    exports: Iterable[str] = (),
    machine: int = PE_MACHINE_AMD64,
    opt_magic: int = PE_OPT_MAGIC_PE32PLUS,
    extra: bytes = b"",
) -> bytes:
    exp_list = list(exports)
    exp_dir_va = 0x1000
    exp_dir_raw = 0x200

    names_table_off = 40
    str_cursor = names_table_off + 4 * len(exp_list)
    encoded_names: list[bytes] = [n.encode("ascii") + b"\x00" for n in exp_list]
    total_exp_size = max(64, str_cursor + sum(len(b) for b in encoded_names))
    edata = bytearray(total_exp_size)
    if exp_list:
        struct.pack_into("<I", edata, 24, len(exp_list))
        struct.pack_into("<I", edata, 32, exp_dir_va + names_table_off)
        cursor = str_cursor
        for idx, raw_name in enumerate(encoded_names):
            struct.pack_into("<I", edata, names_table_off + idx * 4, exp_dir_va + cursor)
            edata[cursor : cursor + len(raw_name)] = raw_name
            cursor += len(raw_name)

    buf = bytearray(exp_dir_raw)
    buf[0:2] = b"MZ"
    e_lfanew = 0x40
    struct.pack_into("<I", buf, 0x3C, e_lfanew)
    buf[e_lfanew : e_lfanew + 4] = b"PE\x00\x00"

    chars = PE_CHAR_EXECUTABLE_IMAGE | (PE_CHAR_DLL if is_dll else 0)
    size_of_opt = 240
    struct.pack_into("<HHIIIHH", buf, e_lfanew + 4, machine, 1, 0, 0, 0, size_of_opt, chars)

    opt_off = e_lfanew + 24
    struct.pack_into("<H", buf, opt_off, opt_magic)
    struct.pack_into("<I", buf, opt_off + 108, 16)
    if exp_list:
        struct.pack_into("<II", buf, opt_off + 112, exp_dir_va, len(edata))

    sec_off = opt_off + size_of_opt
    buf[sec_off : sec_off + 8] = b".edata\x00\x00"
    struct.pack_into("<IIII", buf, sec_off + 8, len(edata), exp_dir_va, len(edata), exp_dir_raw)
    buf.extend(edata)
    if extra:
        buf.extend(extra)
    return bytes(buf)


@dataclass
class SyntheticEntry:
    name: str
    data: bytes = b""
    mode: int = 0o644
    entry_type: bytes = tarfile.REGTYPE
    linkname: str = ""
    uid: int = 0
    gid: int = 0
    uname: str = ""
    gname: str = ""


def _default_synthetic_entries(
    bundle: str = DEFAULT_TEST_BUNDLE,
    *,
    plugin_set: str = "full",
    elf_machine: Optional[int] = None,
) -> list[SyntheticEntry]:
    expected_plugins, _ = _resolve_plugin_set(plugin_set)
    if elf_machine is None:
        elf_machine = _expected_elf_machine_for_stem(bundle) or 62
    dummy_elf = _make_dummy_elf(elf_machine)
    launcher_body = b"#!/usr/bin/env bash\n# Inert synthetic launcher fixture.\nexit 0\n"
    geyser_body = b"#!/usr/bin/env bash\n# Inert synthetic geyser helper fixture.\nexit 0\n"

    entries: list[SyntheticEntry] = [
        SyntheticEntry(bundle, mode=0o755, entry_type=tarfile.DIRTYPE),
        SyntheticEntry(f"{bundle}/beichenmc", data=launcher_body, mode=0o755),
        SyntheticEntry(f"{bundle}/beichenmc-geyser", data=geyser_body, mode=0o755),
        SyntheticEntry(f"{bundle}/xbeichen", data=dummy_elf, mode=0o755),
        SyntheticEntry(f"{bundle}/xbeichen_proxy", data=dummy_elf, mode=0o755),
        SyntheticEntry(f"{bundle}/xb_pregen", data=dummy_elf, mode=0o755),
        SyntheticEntry(f"{bundle}/plugins", mode=0o755, entry_type=tarfile.DIRTYPE),
    ]
    for pname in sorted(expected_plugins):
        entries.append(SyntheticEntry(f"{bundle}/plugins/{pname}", data=dummy_elf, mode=0o755))

    entries.extend(
        [
            SyntheticEntry(f"{bundle}/docs", mode=0o755, entry_type=tarfile.DIRTYPE),
            SyntheticEntry(f"{bundle}/LICENSE", data=b"MIT License\n\nCopyright (c) 2026 XBeichen Contributors\n"),
            SyntheticEntry(f"{bundle}/README.md", data=b"# BeichenMC\nRelease fixture.\n"),
            SyntheticEntry(f"{bundle}/CHANGELOG.md", data=b"# Changelog\nInitial release fixture.\n"),
            SyntheticEntry(f"{bundle}/docs/PROXY_SETUP.md", data=b"# Proxy Setup\nFixture.\n"),
            SyntheticEntry(f"{bundle}/docs/EULA_COMPLIANCE.md", data=b"# EULA Compliance\nFixture.\n"),
            SyntheticEntry(f"{bundle}/docs/GEYSER.md", data=b"# Geyser\nOperator-supplied add-on.\n"),
        ]
    )
    return entries


def _write_synthetic_archive(
    dest_dir: str,
    entries: list[SyntheticEntry],
    *,
    archive_name: Optional[str] = None,
    write_sums: bool = True,
    sums_override: Optional[bytes] = None,
) -> tuple[str, str]:
    os.makedirs(dest_dir, exist_ok=True)
    if archive_name is None:
        archive_name = f"{DEFAULT_TEST_BUNDLE}.tar.gz"
    archive_path = os.path.join(dest_dir, archive_name)
    with tarfile.open(archive_path, mode="w:gz", format=tarfile.GNU_FORMAT) as tf:
        for ent in entries:
            info = tarfile.TarInfo(name=ent.name)
            info.mode = ent.mode
            info.type = ent.entry_type
            info.linkname = ent.linkname
            info.uid = ent.uid
            info.gid = ent.gid
            info.uname = ent.uname
            info.gname = ent.gname
            if ent.entry_type == tarfile.REGTYPE:
                info.size = len(ent.data)
                tf.addfile(info, io.BytesIO(ent.data))
            else:
                info.size = 0
                tf.addfile(info)
    sums_path = os.path.join(dest_dir, "SHA256SUMS")
    if sums_override is not None:
        with open(sums_path, "wb") as fh:
            fh.write(sums_override)
    elif write_sums:
        digest = _sha256_file(archive_path)
        with open(sums_path, "w", encoding="ascii", newline="\n") as fh:
            fh.write(f"{digest}  {archive_name}\n")
    return archive_path, sums_path


class ReleaseArchiveSelfTest(unittest.TestCase):
    STAGE_SCRIPT = DEFAULT_STAGE_SCRIPT

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="beichen-archive-selftest-")
        self.root = self._tmp.name
        self._counter = 0

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _next_dir(self, label: str) -> str:
        self._counter += 1
        return os.path.join(self.root, f"{self._counter:02d}-{label}")

    def _verify_entries(
        self,
        label: str,
        entries: list[SyntheticEntry],
        *,
        archive_name: Optional[str] = None,
        sums_override: Optional[bytes] = None,
        write_sums: bool = True,
        extra_forbidden_paths: Iterable[str] = (),
        plugin_set: str = "full",
        require_awslc_notices: bool = False,
    ) -> VerificationReport:
        out_dir = self._next_dir(label)
        archive_path, sums_path = _write_synthetic_archive(
            out_dir,
            entries,
            archive_name=archive_name,
            write_sums=write_sums,
            sums_override=sums_override,
        )
        return verify_archive(
            archive_path,
            sums_path=sums_path,
            check_elf=True,
            verify_sums=True,
            extra_forbidden_paths=extra_forbidden_paths,
            plugin_set=plugin_set,
            require_awslc_notices=require_awslc_notices,
        )

    def _assert_rejected(self, report: VerificationReport, needle: str) -> None:
        self.assertFalse(report.ok, f"expected rejection containing {needle!r}, got PASS")
        joined = "\n".join(report.issues).lower()
        self.assertIn(needle.lower(), joined, f"expected {needle!r} in issues:\n{joined}")

    def test_expected_plugin_count_is_27(self) -> None:
        self.assertEqual(len(REQUIRED_PLUGINS), 27)
        self.assertEqual(REQUIRED_PLUGIN_COUNT, 27)

    def test_priority_plugin_set_is_exact_14(self) -> None:
        self.assertEqual(len(PRIORITY_PLUGINS), 14)
        self.assertEqual(PRIORITY_PLUGIN_COUNT, 14)
        self.assertTrue(PRIORITY_PLUGINS.issubset(REQUIRED_PLUGINS))

    def test_valid_priority_archive_passes(self) -> None:
        report = self._verify_entries(
            "valid-priority",
            _default_synthetic_entries(plugin_set="priority"),
            plugin_set="priority",
        )
        self.assertTrue(report.ok, report.issues)
        self.assertEqual(report.bundle_name, DEFAULT_TEST_BUNDLE)

    def test_priority_archive_rejects_extra_deferred_plugin(self) -> None:
        dummy_elf = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 56
        entries = _default_synthetic_entries(plugin_set="priority")
        entries.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/plugins/xb_basics.so", data=dummy_elf, mode=0o755)
        )
        self._assert_rejected(
            self._verify_entries("priority-extra", entries, plugin_set="priority"),
            "unexpected plugin in archive",
        )

    def test_priority_archive_rejects_missing_priority_plugin(self) -> None:
        entries = [
            e
            for e in _default_synthetic_entries(plugin_set="priority")
            if e.name != f"{DEFAULT_TEST_BUNDLE}/plugins/xb_sit.so"
        ]
        self._assert_rejected(
            self._verify_entries("priority-missing", entries, plugin_set="priority"),
            "missing required plugins",
        )

    def test_invalid_plugin_set_rejected(self) -> None:
        for bad in ("", "tier1", "FULL", "priority,extra", "../full"):
            with self.subTest(plugin_set=bad):
                self._assert_rejected(
                    self._verify_entries(
                        f"bad-pset-{abs(hash(bad))}",
                        _default_synthetic_entries(),
                        plugin_set=bad,
                    ),
                    "invalid plugin_set",
                )

    def test_stage_release_rejects_invalid_plugin_set(self) -> None:
        bash_exe = _find_bash_executable()
        self.assertIsNotNone(bash_exe, "no usable Bash 4+ executable found")
        assert bash_exe is not None
        stage_arg = _to_bash_path(bash_exe, self.STAGE_SCRIPT)
        root_arg = _to_bash_path(bash_exe, self.root)
        for bad in ("", "tier1", "FULL", "priority2"):
            with self.subTest(plugin_set=bad):
                proc = subprocess.run(
                    [
                        bash_exe,
                        stage_arg,
                        "--version",
                        "v0.0.0-preflight",
                        "--plugin-set",
                        bad,
                        "--skip-build",
                        "--bin-dir",
                        root_arg,
                        "--out",
                        root_arg,
                        "--no-strip",
                    ],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    check=False,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("plugin-set", proc.stderr)

    def test_valid_synthetic_archive_passes(self) -> None:
        report = self._verify_entries("valid", _default_synthetic_entries())
        self.assertTrue(report.ok, report.issues)
        self.assertEqual(report.bundle_name, DEFAULT_TEST_BUNDLE)

    def test_optional_standard_docs_allowed(self) -> None:
        entries = _default_synthetic_entries()
        entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/CONTRIBUTING.md", data=b"# Contributing\n"))
        entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/SECURITY.md", data=b"# Security\n"))
        entries.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/docs/ARCHITECTURE.md", data=b"# Architecture\n")
        )
        entries.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/docs/PLUGIN_GUIDE.md", data=b"# Plugin Guide\n")
        )
        entries.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/docs/MODDING_GUIDE.md", data=b"# Modding Guide\n")
        )
        report = self._verify_entries("optional-docs", entries)
        self.assertTrue(report.ok, report.issues)

    def test_unexpected_doc_rejected(self) -> None:
        unexpected_doc = _default_synthetic_entries()
        unexpected_doc.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/docs/UNEXPECTED.md", data=b"# Unexpected\n")
        )
        self._assert_rejected(
            self._verify_entries("unexpected-doc", unexpected_doc),
            "unexpected file in archive: docs/UNEXPECTED.md",
        )

        unexpected_root_doc = _default_synthetic_entries()
        unexpected_root_doc.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/EXTRA.md", data=b"# Extra\n")
        )
        self._assert_rejected(
            self._verify_entries("unexpected-root-doc", unexpected_root_doc),
            "unexpected file in archive: EXTRA.md",
        )

        unexpected_docs_subdir = _default_synthetic_entries()
        unexpected_docs_subdir.append(
            SyntheticEntry(
                f"{DEFAULT_TEST_BUNDLE}/docs/sub",
                mode=0o755,
                entry_type=tarfile.DIRTYPE,
            )
        )
        self._assert_rejected(
            self._verify_entries("unexpected-docs-subdir", unexpected_docs_subdir),
            "unexpected directory in archive: docs/sub",
        )

    def test_missing_required_root_executables_rejected(self) -> None:
        for req in sorted(REQUIRED_ROOT_EXECS):
            entries = [e for e in _default_synthetic_entries() if e.name != f"{DEFAULT_TEST_BUNDLE}/{req}"]
            report = self._verify_entries(f"missing-{req}", entries)
            self._assert_rejected(report, req)

    def test_missing_and_extra_plugins_rejected(self) -> None:
        missing = [
            e for e in _default_synthetic_entries() if e.name != f"{DEFAULT_TEST_BUNDLE}/plugins/xb_perms.so"
        ]
        self._assert_rejected(self._verify_entries("missing-plugin", missing), "xb_perms.so")

        extra = _default_synthetic_entries()
        dummy_elf = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 56
        extra.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/plugins/xb_extra.so", data=dummy_elf, mode=0o755))
        self._assert_rejected(self._verify_entries("extra-plugin", extra), "unexpected plugin")

    def test_unexpected_root_file_and_directory_rejected(self) -> None:
        entries = _default_synthetic_entries()
        entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/beichenmc-proxy", data=b"x", mode=0o755))
        self._assert_rejected(self._verify_entries("unexpected-file", entries), "unexpected file")

        entries_dir = _default_synthetic_entries()
        entries_dir.append(
            SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/extra_dir", mode=0o755, entry_type=tarfile.DIRTYPE)
        )
        self._assert_rejected(self._verify_entries("unexpected-dir", entries_dir), "unexpected directory")

    def test_missing_required_docs_and_bad_license_rejected(self) -> None:
        for doc in sorted(REQUIRED_DOCS):
            entries = [e for e in _default_synthetic_entries() if e.name != f"{DEFAULT_TEST_BUNDLE}/{doc}"]
            self._assert_rejected(self._verify_entries(f"missing-doc-{doc.replace('/', '_')}", entries), doc)

        bad_lic = _default_synthetic_entries()
        for e in bad_lic:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/LICENSE":
                e.data = b"Proprietary License\n"
        self._assert_rejected(self._verify_entries("bad-license", bad_lic), "mit license")

    def test_executable_and_doc_permissions_enforced(self) -> None:
        cases = (
            ("beichenmc", 0o644, "0o755"),
            ("xbeichen_proxy", 0o644, "0o755"),
            ("plugins/xb_perms.so", 0o644, "0o755"),
            ("xbeichen", 0o700, "0o755"),
            ("beichenmc", 0o777, "0o755"),
            ("beichenmc", 0o4755, "0o755"),
            ("docs/GEYSER.md", 0o755, "non-executable"),
            ("docs/PROXY_SETUP.md", 0o600, "world-readable"),
        )
        for rel, bad_mode, expected_msg in cases:
            entries = _default_synthetic_entries()
            for e in entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/{rel}":
                    e.mode = bad_mode
            self._assert_rejected(
                self._verify_entries(f"mode-{rel.replace('/', '_')}-{oct(bad_mode)}", entries),
                expected_msg,
            )

    def test_symlink_hardlink_and_fifo_rejected(self) -> None:
        extra_sym = _default_synthetic_entries()
        extra_sym.append(
            SyntheticEntry(
                f"{DEFAULT_TEST_BUNDLE}/link",
                mode=0o777,
                entry_type=tarfile.SYMTYPE,
                linkname="beichenmc",
            )
        )
        self._assert_rejected(self._verify_entries("extra-symlink", extra_sym), "symlink")

        sym_launcher = [e for e in _default_synthetic_entries() if e.name != f"{DEFAULT_TEST_BUNDLE}/beichenmc"]
        sym_launcher.append(
            SyntheticEntry(
                f"{DEFAULT_TEST_BUNDLE}/beichenmc",
                mode=0o777,
                entry_type=tarfile.SYMTYPE,
                linkname="xbeichen",
            )
        )
        self._assert_rejected(self._verify_entries("symlink-launcher", sym_launcher), "symlink")

        hard = _default_synthetic_entries()
        hard.append(
            SyntheticEntry(
                f"{DEFAULT_TEST_BUNDLE}/hardlink",
                mode=0o755,
                entry_type=tarfile.LNKTYPE,
                linkname=f"{DEFAULT_TEST_BUNDLE}/beichenmc",
            )
        )
        self._assert_rejected(self._verify_entries("hardlink", hard), "hardlink")

        fifo = _default_synthetic_entries()
        fifo.append(
            SyntheticEntry(
                f"{DEFAULT_TEST_BUNDLE}/pipe",
                mode=0o644,
                entry_type=tarfile.FIFOTYPE,
            )
        )
        self._assert_rejected(self._verify_entries("fifo", fifo), "unsupported tar entry type")

    def test_bad_paths_prefixes_duplicates_and_owners_rejected(self) -> None:
        abs_entries = _default_synthetic_entries()
        abs_entries.append(SyntheticEntry("/etc/passwd", data=b"x", mode=0o644))
        self._assert_rejected(self._verify_entries("abs-path", abs_entries), "absolute")

        dot_entries = _default_synthetic_entries()
        dot_entries.append(SyntheticEntry(f"./{DEFAULT_TEST_BUNDLE}/extra", data=b"x", mode=0o644))
        self._assert_rejected(self._verify_entries("dot-slash", dot_entries), "./")

        trav_entries = _default_synthetic_entries()
        trav_entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/../escape", data=b"x", mode=0o644))
        self._assert_rejected(self._verify_entries("traversal", trav_entries), "traversal")

        dbl_entries = _default_synthetic_entries()
        dbl_entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}//extra", data=b"x", mode=0o644))
        self._assert_rejected(self._verify_entries("double-slash", dbl_entries), "//")

        dup_entries = _default_synthetic_entries()
        dup_entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/README.md", data=b"dup\n", mode=0o644))
        self._assert_rejected(self._verify_entries("dup-member", dup_entries), "duplicate")

        self._assert_rejected(
            self._verify_entries(
                "mismatch-prefix",
                _default_synthetic_entries(),
                archive_name="beichenmc-v9.9.9-linux-x86_64.tar.gz",
            ),
            "does not match archive name",
        )

        macos_bundle = "beichenmc-v1.0.0-alpha.1-macos-arm64"
        self._assert_rejected(
            self._verify_entries(
                "non-linux",
                _default_synthetic_entries(macos_bundle),
                archive_name=f"{macos_bundle}.tar.gz",
            ),
            "invalid archive name/prefix",
        )

        other_bundle = "otherproj-v1.0.0-linux-x86_64"
        self._assert_rejected(
            self._verify_entries(
                "bad-prefix",
                _default_synthetic_entries(other_bundle),
                archive_name=f"{other_bundle}.tar.gz",
            ),
            "invalid archive name/prefix",
        )

        bad_uid = _default_synthetic_entries()
        bad_uid[1].uid = 1000
        self._assert_rejected(self._verify_entries("bad-uid", bad_uid), "non-zero uid/gid")

        bad_uname = _default_synthetic_entries()
        bad_uname[1].uname = "builder"
        self._assert_rejected(self._verify_entries("bad-uname", bad_uname), "non-root owner/group")

    def test_mojang_native_bedrock_and_binary_format_leaks_rejected(self) -> None:
        for bad_rel in (
            "vanilla-data/blocks.json",
            "en_us.json",
            "eula.txt",
            "forwarding.secret",
            "proxy.toml",
            "server.toml",
            "config.yml",
            "Geyser-Standalone.jar",
            "bedrock/mappings.bin.zlib",
            "via/mappings.bin.zlib",
        ):
            entries = _default_synthetic_entries()
            entries.append(SyntheticEntry(f"{DEFAULT_TEST_BUNDLE}/{bad_rel}", data=b"x", mode=0o644))
            self._assert_rejected(
                self._verify_entries(f"forb-{bad_rel.replace('/', '_')}", entries),
                "forbidden",
            )

        jar_so = _default_synthetic_entries()
        for e in jar_so:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/plugins/xb_perms.so":
                e.data = b"PK\x03\x04fakejar"
        self._assert_rejected(self._verify_entries("jar-magic", jar_so), "zip/jar")

        non_elf = _default_synthetic_entries()
        for e in non_elf:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/xbeichen":
                e.data = b"#!/bin/sh\nexit 0\n"
        self._assert_rejected(self._verify_entries("non-elf", non_elf), "elf")

        wasm_bin = _default_synthetic_entries()
        for e in wasm_bin:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/xb_pregen":
                e.data = b"\x00asm\x01\x00\x00\x00"
        self._assert_rejected(self._verify_entries("wasm-magic", wasm_bin), "webassembly")

        for label, sym in (
            ("bedrock-proto", b"xb_bedrock_proto"),
            ("bedrock-geyser", b"xb_geyser_serve"),
        ):
            entries = _default_synthetic_entries()
            for e in entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/xbeichen_proxy":
                    e.data = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 32 + sym + b"\x00"
            self._assert_rejected(self._verify_entries(label, entries), "native bedrock")

        sh_launcher = _default_synthetic_entries()
        for e in sh_launcher:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/beichenmc":
                e.data = b"#!/bin/sh\nexit 0\n"
        self._assert_rejected(self._verify_entries("sh-launcher", sh_launcher), "bash shebang")

        crlf_launcher = _default_synthetic_entries()
        for e in crlf_launcher:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/beichenmc":
                e.data = b"#!/usr/bin/env bash\r\nexit 0\r\n"
        self._assert_rejected(self._verify_entries("crlf-launcher", crlf_launcher), "lf line endings")

    def test_private_material_and_build_path_leaks_rejected(self) -> None:
        secret_samples = (
            ("brand", "".join(["es", "pec", "tral"]).encode("ascii"), "internal-brand"),
            ("tailnet", "".join(["tail", "246", "705"]).encode("ascii"), "internal-tailnet"),
            ("host", "".join(["sp", "rk"]).encode("ascii"), "internal-host-"),
            ("token", "".join(["gh", "p_", "A" * 36]).encode("ascii"), "github-token"),
            (
                "privkey",
                "".join(["-----BE", "GIN OPENSSH PRI", "VATE KEY-----"]).encode("ascii"),
                "private-key-header",
            ),
            ("tailscale-ip", "".join(["100.", "64.", "10.", "20"]).encode("ascii"), "tailscale"),
            ("email", "".join(["alice", "@", "private-corp", ".test"]).encode("ascii"), "email pii"),
            (
                "copyleft-spdx",
                "".join(["SPDX-License-Identifier: ", "G", "PL-3.0-only"]).encode("ascii"),
                "copyleft-spdx",
            ),
        )
        for label, sample, needle in secret_samples:
            entries = _default_synthetic_entries()
            for e in entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/docs/GEYSER.md":
                    e.data = b"# Geyser\n" + sample + b"\n"
            self._assert_rejected(self._verify_entries(f"leak-{label}", entries), needle)

        bin_path = _default_synthetic_entries()
        leaked_dir = "".join(["/ho", "me/builder/ws"]).encode("ascii")
        for e in bin_path:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/xbeichen":
                e.data = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 32 + leaked_dir + b"\x00"
        self._assert_rejected(self._verify_entries("bin-home-leak", bin_path), "build/home path")

        bin_tok = _default_synthetic_entries()
        leaked_tok = "".join(["gh", "p_", "B" * 36]).encode("ascii")
        for e in bin_tok:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/plugins/xb_chat.so":
                e.data = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 32 + leaked_tok + b"\x00"
        self._assert_rejected(self._verify_entries("bin-token-leak", bin_tok), "github-token")

        extra_path_entries = _default_synthetic_entries()
        custom_leak = "/opt/private-build-root-xyz"
        for e in extra_path_entries:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/xb_pregen":
                e.data = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 32 + custom_leak.encode("ascii") + b"\x00"
        self._assert_rejected(
            self._verify_entries("bin-custom-path", extra_path_entries, extra_forbidden_paths=(custom_leak,)),
            "leaked local path",
        )

    def test_sha256sums_mutations_rejected(self) -> None:
        self._assert_rejected(
            self._verify_entries("sums-missing", _default_synthetic_entries(), write_sums=False),
            "sha256sums missing",
        )

        sym_dir = self._next_dir("sums-symlink")
        arch, sums = _write_synthetic_archive(sym_dir, _default_synthetic_entries())
        real_sums = os.path.join(sym_dir, "REAL_SUMS")
        os.rename(sums, real_sums)
        os.symlink(real_sums, sums)
        self._assert_rejected(verify_archive(arch, sums_path=sums), "must not be a symlink")

        bad_digest = ("0" * 64 + f"  {DEFAULT_TEST_BUNDLE}.tar.gz\n").encode("ascii")
        self._assert_rejected(
            self._verify_entries("sums-mismatch", _default_synthetic_entries(), sums_override=bad_digest),
            "mismatch",
        )

        wrong_name = ("0" * 64 + "  wrong.tar.gz\n").encode("ascii")
        self._assert_rejected(
            self._verify_entries("sums-wrong-name", _default_synthetic_entries(), sums_override=wrong_name),
            "exactly one entry",
        )

        single_space = ("0" * 64 + f" {DEFAULT_TEST_BUNDLE}.tar.gz\n").encode("ascii")
        self._assert_rejected(
            self._verify_entries("sums-malformed", _default_synthetic_entries(), sums_override=single_space),
            "malformed",
        )

        traversal = ("0" * 64 + f"  ../{DEFAULT_TEST_BUNDLE}.tar.gz\n").encode("ascii")
        self._assert_rejected(
            self._verify_entries("sums-traversal", _default_synthetic_entries(), sums_override=traversal),
            "malformed",
        )

        crlf = ("0" * 64 + f"  {DEFAULT_TEST_BUNDLE}.tar.gz\r\n").encode("ascii")
        self._assert_rejected(
            self._verify_entries("sums-crlf", _default_synthetic_entries(), sums_override=crlf),
            "lf line endings",
        )

        extra_dir = self._next_dir("sums-extra")
        arch2, sums2 = _write_synthetic_archive(extra_dir, _default_synthetic_entries())
        digest2 = _sha256_file(arch2)
        with open(sums2, "w", encoding="ascii", newline="\n") as fh:
            fh.write(f"{digest2}  {DEFAULT_TEST_BUNDLE}.tar.gz\n")
            fh.write(f"{'1' * 64}  stale.tar.gz\n")
        self._assert_rejected(verify_archive(arch2, sums_path=sums2), "exactly one entry")

    def test_stage_release_rejects_invalid_archive_epochs(self) -> None:
        bash_exe = _find_bash_executable()
        self.assertIsNotNone(bash_exe, "no usable Bash 4+ executable found")
        assert bash_exe is not None
        stage_arg = _to_bash_path(bash_exe, self.STAGE_SCRIPT)
        root_arg = _to_bash_path(bash_exe, self.root)
        for epoch in ("", "-1", "1.5", "8589934592", "99999999999"):
            with self.subTest(epoch=epoch):
                proc = subprocess.run(
                    [
                        bash_exe,
                        stage_arg,
                        "--version",
                        "v0.0.0-preflight",
                        "--arch",
                        "linux-x86_64",
                        "--skip-build",
                        "--bin-dir",
                        root_arg,
                        "--out",
                        root_arg,
                        "--no-strip",
                    ],
                    env={**os.environ, "SOURCE_DATE_EPOCH": epoch},
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    check=False,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("SOURCE_DATE_EPOCH", proc.stderr)

    def test_valid_arm64_and_aarch64_archives_pass(self) -> None:
        for arch in ("linux-arm64", "linux-aarch64"):
            with self.subTest(arch=arch):
                bundle = f"beichenmc-v1.0.0-alpha.1-{arch}"
                report = self._verify_entries(
                    f"valid-{arch}",
                    _default_synthetic_entries(bundle, plugin_set="priority", elf_machine=183),
                    archive_name=f"{bundle}.tar.gz",
                    plugin_set="priority",
                )
                self.assertTrue(report.ok, report.issues)

    def test_elf_machine_mismatch_rejected(self) -> None:
        self._assert_rejected(
            self._verify_entries(
                "x86-with-arm64-elf",
                _default_synthetic_entries(DEFAULT_TEST_BUNDLE, plugin_set="priority", elf_machine=183),
                plugin_set="priority",
            ),
            "e_machine mismatch: expected 62, got 183",
        )
        self._assert_rejected(
            self._verify_entries(
                "arm64-with-x86-elf",
                _default_synthetic_entries(DEFAULT_TEST_ARM64_BUNDLE, plugin_set="priority", elf_machine=62),
                archive_name=f"{DEFAULT_TEST_ARM64_BUNDLE}.tar.gz",
                plugin_set="priority",
            ),
            "e_machine mismatch: expected 183, got 62",
        )
        entries_32 = _default_synthetic_entries(DEFAULT_TEST_BUNDLE, plugin_set="priority")
        for e in entries_32:
            if e.name == f"{DEFAULT_TEST_BUNDLE}/xbeichen":
                e.data = _make_dummy_elf(62, ei_class=1)
        self._assert_rejected(
            self._verify_entries("elf32-rejected", entries_32, plugin_set="priority"),
            "EI_CLASS=2",
        )

    def test_stage_release_skip_build_preflight_rejects_missing_proxy(self) -> None:
        issues = verify_stage_skip_build_preflight(self.STAGE_SCRIPT)
        self.assertEqual(issues, [], "\n".join(issues))

    def test_license_awslc_sections_validated_and_not_weakened(self) -> None:
        from unittest import mock

        mit_prefix = "MIT License\n\nCopyright (c) 2026 XBeichen Contributors\n"
        fake_notice = "Synthetic Notice\nAll Rights Reserved. \n"
        sample_email = "".join(["example-author", "@", "example", ".invalid"])
        sample_dual = "".join(["GNU ", "General Public ", "License", " Version 2"])
        fake_lic = (
            "Synthetic Third-Party License\n"
            f"Contact: {sample_email}\n"
            f"Dual-licensed with {sample_dual}; BSD-3-Clause elected.\n"
        )
        fake_notice_sha = hashlib.sha256(fake_notice.encode("utf-8")).hexdigest()
        fake_lic_sha = hashlib.sha256(fake_lic.encode("utf-8")).hexdigest()
        combined = (
            mit_prefix + AWSLC_NOTICE_HEADER + fake_notice + AWSLC_LICENSE_HEADER + fake_lic
        )

        # Require flag rejects plain MIT LICENSE without AWS-LC sections.
        self._assert_rejected(
            self._verify_entries(
                "lic-missing-awslc",
                _default_synthetic_entries(plugin_set="priority"),
                plugin_set="priority",
                require_awslc_notices=True,
            ),
            "missing appended aws-lc",
        )

        with (
            mock.patch(f"{__name__}.AWSLC_NOTICE_SHA256", fake_notice_sha),
            mock.patch(f"{__name__}.AWSLC_LICENSE_SHA256", fake_lic_sha),
        ):
            # Exact pinned blocks pass even when upstream text contains attribution emails / dual-license prose.
            ok_entries = _default_synthetic_entries(plugin_set="priority")
            for e in ok_entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/LICENSE":
                    e.data = combined.encode("utf-8")
            ok_rep = self._verify_entries(
                "lic-awslc-valid",
                ok_entries,
                plugin_set="priority",
                require_awslc_notices=True,
            )
            self.assertTrue(ok_rep.ok, ok_rep.issues)

            # Single-byte alteration in NOTICE (trailing space stripped) fails closed.
            bad_notice_entries = _default_synthetic_entries(plugin_set="priority")
            for e in bad_notice_entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/LICENSE":
                    e.data = (
                        mit_prefix
                        + AWSLC_NOTICE_HEADER
                        + fake_notice.replace(" \n", "\n")
                        + AWSLC_LICENSE_HEADER
                        + fake_lic
                    ).encode("utf-8")
            self._assert_rejected(
                self._verify_entries(
                    "lic-awslc-bad-notice",
                    bad_notice_entries,
                    plugin_set="priority",
                    require_awslc_notices=True,
                ),
                "notice.aws-lc content does not match",
            )

            # Extra appended text (e.g. unrelated license text) invalidates pinned LICENSE hash and scans strictly.
            bad_lic_entries = _default_synthetic_entries(plugin_set="priority")
            for e in bad_lic_entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/LICENSE":
                    e.data = (combined + "\nUnrelated extra license\n").encode("utf-8")
            bad_lic_rep = self._verify_entries(
                "lic-awslc-extra-tail",
                bad_lic_entries,
                plugin_set="priority",
                require_awslc_notices=True,
            )
            self._assert_rejected(bad_lic_rep, "license.aws-lc content does not match")
            self._assert_rejected(bad_lic_rep, "email pii")
            self._assert_rejected(bad_lic_rep, "copyleft-header")

            # Linux rejects CRLF inside AWS-LC blocks.
            crlf_entries = _default_synthetic_entries(plugin_set="priority")
            for e in crlf_entries:
                if e.name == f"{DEFAULT_TEST_BUNDLE}/LICENSE":
                    e.data = (
                        mit_prefix
                        + AWSLC_NOTICE_HEADER
                        + fake_notice.replace("\n", "\r\n")
                        + AWSLC_LICENSE_HEADER
                        + fake_lic.replace("\n", "\r\n")
                    ).encode("utf-8")
            self._assert_rejected(
                self._verify_entries(
                    "lic-awslc-linux-crlf",
                    crlf_entries,
                    plugin_set="priority",
                    require_awslc_notices=True,
                ),
                "notice.aws-lc content does not match",
            )

            # Malformed delimiters / reversed order / missing MIT in prefix all fail closed.
            for label, payload, needle in (
                ("only-notice-hdr", mit_prefix + AWSLC_NOTICE_HEADER + fake_notice, "malformed"),
                ("dup-notice-hdr", combined + AWSLC_NOTICE_HEADER, "malformed"),
                (
                    "reversed-hdr",
                    mit_prefix + AWSLC_LICENSE_HEADER + fake_lic + AWSLC_NOTICE_HEADER + fake_notice,
                    "order",
                ),
                (
                    "no-mit-prefix",
                    "Header Only\n" + AWSLC_NOTICE_HEADER + fake_notice + AWSLC_LICENSE_HEADER + fake_lic,
                    "mit license",
                ),
                (
                    "leak-in-mit-prefix",
                    mit_prefix
                    + "".join(["alice", "@", "private-corp", ".test"])
                    + "\n"
                    + AWSLC_NOTICE_HEADER
                    + fake_notice
                    + AWSLC_LICENSE_HEADER
                    + fake_lic,
                    "email pii",
                ),
            ):
                with self.subTest(case=label):
                    entries = _default_synthetic_entries(plugin_set="priority")
                    for e in entries:
                        if e.name == f"{DEFAULT_TEST_BUNDLE}/LICENSE":
                            e.data = payload.encode("utf-8")
                    self._assert_rejected(
                        self._verify_entries(
                            f"lic-malformed-{label}",
                            entries,
                            plugin_set="priority",
                            require_awslc_notices=True,
                        ),
                        needle,
                    )

    def test_stage_release_awslc_license_provenance_fail_closed(self) -> None:
        bash_exe = _find_bash_executable()
        self.assertIsNotNone(bash_exe, "no usable Bash 4+ executable found")
        assert bash_exe is not None
        stage_arg = _to_bash_path(bash_exe, self.STAGE_SCRIPT)

        bin_dir = os.path.join(self.root, "awslc-bins")
        os.makedirs(bin_dir, mode=0o755)
        dummy_elf = _make_dummy_elf(62)
        for name in ("xbeichen", "xbeichen_proxy", "xb_pregen"):
            _write_dummy_exec(os.path.join(bin_dir, name), dummy_elf)
        bin_arg = _to_bash_path(bash_exe, bin_dir)

        def run_stage(label: str, *, pkg_cache: Optional[str], arch: str = "linux-x86_64") -> subprocess.CompletedProcess[str]:
            out_dir = os.path.join(self.root, f"out-{label}")
            env = dict(os.environ)
            env.pop("BLOOD_PKG_CACHE", None)
            if pkg_cache is not None:
                env["BLOOD_PKG_CACHE"] = _to_bash_path(bash_exe, pkg_cache)
            return subprocess.run(
                [
                    bash_exe,
                    stage_arg,
                    "--version",
                    "v0.0.0-lictest",
                    "--arch",
                    arch,
                    "--skip-build",
                    "--bin-dir",
                    bin_arg,
                    "--out",
                    _to_bash_path(bash_exe, out_dir),
                    "--no-strip",
                ],
                cwd=REPO_ROOT,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )

        def make_cache(
            label: str,
            sha: str = AWSLC_LINUX_X64_SHA256,
            *,
            receipt_bytes: Optional[bytes] = None,
            write_receipt: bool = True,
            write_notice: bool = True,
            write_license: bool = True,
            notice_bytes: bytes = b"bad-notice\n",
            license_bytes: bytes = b"bad-license\n",
            metadata_text: Optional[str] = None,
            symlink_slot: bool = False,
            symlink_license: bool = False,
            symlink_meta: bool = False,
        ) -> str:
            cache = os.path.join(self.root, f"cache-{label}")
            native = os.path.join(cache, "native")
            os.makedirs(native, mode=0o755)
            slot = os.path.join(native, sha)
            if symlink_slot:
                real_slot = os.path.join(self.root, f"real-slot-{label}")
                os.makedirs(os.path.join(real_slot, "lib"), mode=0o755)
                os.makedirs(os.path.join(real_slot, "licenses"), mode=0o755)
                os.symlink(real_slot, slot)
                return cache
            os.makedirs(os.path.join(slot, "lib"), mode=0o755)
            os.makedirs(os.path.join(slot, "licenses"), mode=0o755)
            if write_receipt:
                raw_rcpt = receipt_bytes if receipt_bytes is not None else (sha + "\n").encode("ascii")
                with open(os.path.join(slot, ".archive-sha256"), "wb") as fh:
                    fh.write(raw_rcpt)
            if write_notice:
                with open(os.path.join(slot, "licenses", "NOTICE.aws-lc"), "wb") as fh:
                    fh.write(notice_bytes)
            if write_license:
                lic_path = os.path.join(slot, "licenses", "LICENSE.aws-lc")
                if symlink_license:
                    real_lic = os.path.join(self.root, f"real-lic-{label}")
                    with open(real_lic, "wb") as fh:
                        fh.write(license_bytes)
                    os.symlink(real_lic, lic_path)
                else:
                    with open(lic_path, "wb") as fh:
                        fh.write(license_bytes)
            if symlink_meta:
                real_meta = os.path.join(self.root, f"real-meta-{label}.json")
                with open(real_meta, "w", encoding="utf-8") as fh:
                    fh.write('{"target": "linux-x64"}')
                os.symlink(real_meta, os.path.join(slot, "metadata.json"))
            elif metadata_text is not None:
                with open(os.path.join(slot, "metadata.json"), "w", encoding="utf-8") as fh:
                    fh.write(metadata_text)
            return cache

        cases: list[tuple[str, Optional[str], str, str]] = [
            ("unset-cache", None, "linux-x86_64", "BLOOD_PKG_CACHE"),
            ("missing-slot", os.path.join(self.root, "empty-cache"), "linux-x86_64", "native cache directory"),
            ("wrong-arch-slot", make_cache("wrong-arch", sha=AWSLC_LINUX_ARM64_SHA256), "linux-x86_64", AWSLC_LINUX_X64_SHA256),
            ("symlink-slot", make_cache("sym-slot", symlink_slot=True) + "/", "linux-x86_64", "non-symlink"),
            ("missing-receipt", make_cache("no-rcpt", write_receipt=False), "linux-x86_64", ".archive-sha256"),
            ("bad-receipt", make_cache("bad-rcpt", receipt_bytes=(AWSLC_LINUX_ARM64_SHA256 + "\n").encode("ascii")), "linux-x86_64", "receipt mismatch"),
            ("nul-receipt", make_cache("nul-rcpt", receipt_bytes=(AWSLC_LINUX_X64_SHA256 + "\x00\n").encode("ascii")), "linux-x86_64", "NUL byte"),
            ("oversize-receipt", make_cache("big-rcpt", receipt_bytes=b"a" * 200), "linux-x86_64", "size out of bounds"),
            ("bad-meta-target", make_cache("bad-meta", metadata_text='{"version":"5.19.0-1","target":"linux-arm64"}'), "linux-x86_64", "metadata.json target mismatch"),
            ("symlink-meta", make_cache("sym-meta", symlink_meta=True), "linux-x86_64", "symlinked AWS-LC metadata.json"),
            ("missing-notice", make_cache("no-notice", write_notice=False), "linux-x86_64", "NOTICE.aws-lc"),
            ("missing-license", make_cache("no-lic", write_license=False), "linux-x86_64", "LICENSE.aws-lc"),
            ("symlink-license", make_cache("sym-lic", symlink_license=True), "linux-x86_64", "regular non-symlink"),
            ("bad-notice-sha", make_cache("bad-notice-sha"), "linux-x86_64", "NOTICE.aws-lc SHA-256 mismatch"),
        ]
        # Slot without include/ or lib/ must fail closed.
        no_inc_lib = make_cache("no-inc-lib")
        shutil.rmtree(os.path.join(no_inc_lib, "native", AWSLC_LINUX_X64_SHA256, "lib"))
        cases.append(("missing-inc-lib", no_inc_lib, "linux-x86_64", "missing include/ and lib/"))
        # Assert no archive or SHA256SUMS was emitted in any failing case.
        os.makedirs(os.path.join(self.root, "empty-cache"), mode=0o755)
        for label, cache_path, arch, needle in cases:
            with self.subTest(case=label):
                proc = run_stage(label, pkg_cache=cache_path, arch=arch)
                self.assertNotEqual(proc.returncode, 0, f"{label}: unexpectedly succeeded")
                self.assertIn(needle.lower(), (proc.stdout + proc.stderr).lower(), f"{label}: output={proc.stderr!r}")
                out_dir = os.path.join(self.root, f"out-{label}")
                if os.path.isdir(out_dir):
                    leaked = [f for f in os.listdir(out_dir) if f.endswith(".tar.gz") or f == "SHA256SUMS"]
                    self.assertEqual(leaked, [], f"{label}: unexpectedly emitted {leaked}")

        # Trailing-slash symlinked cache check and '0'+LF hex-boundary receipt regression check.
        real_cache = make_cache("real-for-symcache")
        sym_cache = os.path.join(self.root, "sym-cache")
        os.symlink(real_cache, sym_cache)
        proc_sym_cache = run_stage("sym-cache-slash", pkg_cache=sym_cache + "/")
        self.assertNotEqual(proc_sym_cache.returncode, 0)
        self.assertIn("non-symlink", proc_sym_cache.stderr.lower())

        # '0' (0x30) followed by LF (0x0a) must NOT false-positive as a NUL byte (0x00).
        zero_lf_cache = make_cache("zero-lf-rcpt", receipt_bytes=("0" * 64 + "\n").encode("ascii"))
        proc_zero_lf = run_stage("zero-lf-rcpt", pkg_cache=zero_lf_cache)
        self.assertNotEqual(proc_zero_lf.returncode, 0)
        self.assertIn("receipt mismatch", proc_zero_lf.stderr.lower())
        self.assertNotIn("nul byte", proc_zero_lf.stderr.lower())


def _default_windows_entries(
    bundle: str = DEFAULT_TEST_WINDOWS_BUNDLE,
    *,
    plugin_set: str = "priority",
) -> list[SyntheticEntry]:
    expected_plugins, _ = _resolve_windows_plugin_set(plugin_set)
    host_pe = _make_dummy_pe_amd64(is_dll=False, exports=["blood_rt_init", "xb_hot_state"])
    exe_pe = _make_dummy_pe_amd64(is_dll=False, exports=[])
    dll_pe = _make_dummy_pe_amd64(is_dll=True, exports=[WINDOWS_PLUGIN_REQUIRED_EXPORT])

    entries: list[SyntheticEntry] = [
        SyntheticEntry(f"{bundle}/", entry_type=tarfile.DIRTYPE),
        SyntheticEntry(f"{bundle}/beichenmc.cmd", data=b"@echo off\r\necho launcher\r\n"),
        SyntheticEntry(f"{bundle}/beichenmc.ps1", data=b"# BeichenMC launcher fixture\n"),
        SyntheticEntry(f"{bundle}/beichenmc-geyser.cmd", data=b"@echo off\r\necho geyser\r\n"),
        SyntheticEntry(f"{bundle}/beichenmc-geyser.ps1", data=b"# BeichenMC geyser fixture\n"),
        SyntheticEntry(f"{bundle}/xbeichen.exe", data=host_pe),
        SyntheticEntry(f"{bundle}/xbeichen_proxy.exe", data=exe_pe),
        SyntheticEntry(f"{bundle}/xb_pregen.exe", data=exe_pe),
        SyntheticEntry(f"{bundle}/plugins/", entry_type=tarfile.DIRTYPE),
    ]
    for pname in sorted(expected_plugins):
        entries.append(SyntheticEntry(f"{bundle}/plugins/{pname}", data=dll_pe))
    entries.extend(
        [
            SyntheticEntry(f"{bundle}/docs/", entry_type=tarfile.DIRTYPE),
            SyntheticEntry(f"{bundle}/LICENSE", data=b"MIT License\n\nCopyright (c) 2026 XBeichen Contributors\n"),
            SyntheticEntry(f"{bundle}/README.md", data=b"# BeichenMC\nWindows fixture.\n"),
            SyntheticEntry(f"{bundle}/CHANGELOG.md", data=b"# Changelog\nWindows fixture.\n"),
            SyntheticEntry(f"{bundle}/docs/PROXY_SETUP.md", data=b"# Proxy Setup\nFixture.\n"),
            SyntheticEntry(f"{bundle}/docs/EULA_COMPLIANCE.md", data=b"# EULA Compliance\nFixture.\n"),
            SyntheticEntry(f"{bundle}/docs/GEYSER.md", data=b"# Geyser\nOperator-supplied add-on.\n"),
        ]
    )
    return entries


def _write_synthetic_zip(
    dest_dir: str,
    entries: list[SyntheticEntry],
    *,
    archive_name: Optional[str] = None,
    write_sums: bool = True,
    sums_override: Optional[bytes] = None,
    external_attrs: Optional[dict[str, int]] = None,
) -> tuple[str, str]:
    os.makedirs(dest_dir, exist_ok=True)
    if archive_name is None:
        archive_name = f"{DEFAULT_TEST_WINDOWS_BUNDLE}.zip"
    archive_path = os.path.join(dest_dir, archive_name)
    attrs = external_attrs or {}
    with zipfile.ZipFile(archive_path, mode="w", compression=zipfile.ZIP_DEFLATED) as zf:
        for ent in entries:
            zi = zipfile.ZipInfo(filename=ent.name)
            # Preserve literal member bytes (e.g. backslashes or NULs) because
            # ZipInfo.__init__ normalizes os.sep to "/" on Windows.
            zi.orig_filename = ent.name
            zi.filename = ent.name
            zi.compress_type = zipfile.ZIP_DEFLATED
            if ent.name in attrs:
                zi.external_attr = attrs[ent.name]
            if ent.entry_type == tarfile.DIRTYPE:
                zf.writestr(zi, b"")
            else:
                zf.writestr(zi, ent.data)
    sums_path = os.path.join(dest_dir, "SHA256SUMS")
    if sums_override is not None:
        with open(sums_path, "wb") as fh:
            fh.write(sums_override)
    elif write_sums:
        digest = _sha256_file(archive_path)
        with open(sums_path, "w", encoding="ascii", newline="\n") as fh:
            fh.write(f"{digest}  {archive_name}\n")
    return archive_path, sums_path


class WindowsReleaseArchiveSelfTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="beichen-win-archive-selftest-")
        self.root = self._tmp.name
        self._counter = 0

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _next_dir(self, label: str) -> str:
        self._counter += 1
        return os.path.join(self.root, f"{self._counter:02d}-{label}")

    def _verify_entries(
        self,
        label: str,
        entries: list[SyntheticEntry],
        *,
        archive_name: Optional[str] = None,
        sums_override: Optional[bytes] = None,
        write_sums: bool = True,
        plugin_set: str = "priority",
        external_attrs: Optional[dict[str, int]] = None,
        require_awslc_notices: bool = False,
    ) -> VerificationReport:
        out_dir = self._next_dir(label)
        archive_path, sums_path = _write_synthetic_zip(
            out_dir,
            entries,
            archive_name=archive_name,
            write_sums=write_sums,
            sums_override=sums_override,
            external_attrs=external_attrs,
        )
        return verify_zip_archive(
            archive_path,
            sums_path=sums_path,
            check_pe=True,
            verify_sums=True,
            plugin_set=plugin_set,
            require_awslc_notices=require_awslc_notices,
        )

    def _assert_rejected(self, report: VerificationReport, needle: str) -> None:
        self.assertFalse(report.ok, f"expected rejection containing {needle!r}, got PASS")
        joined = "\n".join(report.issues).lower()
        self.assertIn(needle.lower(), joined, f"expected {needle!r} in issues:\n{joined}")

    def test_valid_windows_priority_and_full_zips_pass(self) -> None:
        for pset in ("priority", "full"):
            with self.subTest(plugin_set=pset):
                report = self._verify_entries(
                    f"valid-win-{pset}",
                    _default_windows_entries(plugin_set=pset),
                    plugin_set=pset,
                )
                self.assertTrue(report.ok, report.issues)
                self.assertEqual(report.bundle_name, DEFAULT_TEST_WINDOWS_BUNDLE)

    def test_windows_plugin_set_matches_linux_names(self) -> None:
        for pset in ("priority", "full"):
            so_set, so_cnt = _resolve_plugin_set(pset)
            dll_set, dll_cnt = _resolve_windows_plugin_set(pset)
            self.assertEqual(so_cnt, dll_cnt)
            self.assertEqual({p[:-3] for p in so_set}, {p[:-4] for p in dll_set})

    def test_windows_missing_launcher_pair_member_rejected(self) -> None:
        for req in sorted(WINDOWS_LAUNCHERS):
            with self.subTest(missing=req):
                entries = [
                    e for e in _default_windows_entries() if e.name != f"{DEFAULT_TEST_WINDOWS_BUNDLE}/{req}"
                ]
                self._assert_rejected(self._verify_entries(f"miss-{req}", entries), req)

    def test_windows_rejects_linux_launchers_and_so_plugins(self) -> None:
        for bad_rel, payload in (
            ("beichenmc", b"#!/usr/bin/env bash\nexit 0\n"),
            ("beichenmc-geyser", b"#!/usr/bin/env bash\nexit 0\n"),
            ("plugins/xb_perms.so", _make_dummy_elf(62)),
        ):
            entries = _default_windows_entries()
            entries.append(SyntheticEntry(f"{DEFAULT_TEST_WINDOWS_BUNDLE}/{bad_rel}", data=payload))
            self._assert_rejected(
                self._verify_entries(f"linux-in-win-{bad_rel.replace('/', '_')}", entries),
                "unexpected",
            )

    def test_windows_pe_machine_pe32_and_dll_flag_enforced(self) -> None:
        bad_machine = _default_windows_entries()
        for e in bad_machine:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/xbeichen.exe":
                e.data = _make_dummy_pe_amd64(is_dll=False, exports=["blood_rt_init"], machine=0x014C)
        self._assert_rejected(self._verify_entries("pe-i386", bad_machine), "machine mismatch")

        bad_arm = _default_windows_entries()
        for e in bad_arm:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/xbeichen_proxy.exe":
                e.data = _make_dummy_pe_amd64(is_dll=False, machine=0xAA64)
        self._assert_rejected(self._verify_entries("pe-arm64", bad_arm), "machine mismatch")

        bad_pe32 = _default_windows_entries()
        for e in bad_pe32:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/xb_pregen.exe":
                e.data = _make_dummy_pe_amd64(is_dll=False, opt_magic=0x010B)
        self._assert_rejected(self._verify_entries("pe32-not-plus", bad_pe32), "pe32+")

        exe_is_dll = _default_windows_entries()
        for e in exe_is_dll:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/xbeichen_proxy.exe":
                e.data = _make_dummy_pe_amd64(is_dll=True)
        self._assert_rejected(self._verify_entries("exe-as-dll", exe_is_dll), "expected pe exe")

        dll_is_exe = _default_windows_entries()
        for e in dll_is_exe:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/plugins/xb_perms.dll":
                e.data = _make_dummy_pe_amd64(is_dll=False, exports=[WINDOWS_PLUGIN_REQUIRED_EXPORT])
        self._assert_rejected(self._verify_entries("dll-as-exe", dll_is_exe), "expected pe dll")

    def test_windows_missing_required_exports_rejected(self) -> None:
        host_no_exp = _default_windows_entries()
        for e in host_no_exp:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/xbeichen.exe":
                e.data = _make_dummy_pe_amd64(is_dll=False, exports=["other_sym"])
        self._assert_rejected(self._verify_entries("host-no-exp", host_no_exp), "missing required host runtime export")

        plug_no_exp = _default_windows_entries()
        for e in plug_no_exp:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/plugins/xb_chat.dll":
                e.data = _make_dummy_pe_amd64(is_dll=True, exports=["other_sym"])
        self._assert_rejected(self._verify_entries("plug-no-exp", plug_no_exp), "xb_plugin_on_event")

    def test_windows_zip_traversal_and_security_controls(self) -> None:
        cases = (
            ("trav", f"{DEFAULT_TEST_WINDOWS_BUNDLE}/../escape.txt", "traversal"),
            ("backslash", f"{DEFAULT_TEST_WINDOWS_BUNDLE}\\evil.txt", "unsafe characters"),
            ("abs", "/etc/passwd", "absolute"),
            ("dot-slash", f"./{DEFAULT_TEST_WINDOWS_BUNDLE}/extra.txt", "./"),
            ("dbl-slash", f"{DEFAULT_TEST_WINDOWS_BUNDLE}//extra.txt", "//"),
            ("colon", f"{DEFAULT_TEST_WINDOWS_BUNDLE}/C:evil.txt", "colon"),
            ("dup-case", f"{DEFAULT_TEST_WINDOWS_BUNDLE}/readme.md", "case-insensitive duplicate"),
        )
        for label, bad_name, needle in cases:
            with self.subTest(case=label):
                entries = _default_windows_entries()
                entries.append(SyntheticEntry(bad_name, data=b"x"))
                self._assert_rejected(self._verify_entries(label, entries), needle)

        sym_entries = _default_windows_entries()
        sym_name = f"{DEFAULT_TEST_WINDOWS_BUNDLE}/link"
        sym_entries.append(SyntheticEntry(sym_name, data=b"beichenmc.cmd"))
        self._assert_rejected(
            self._verify_entries(
                "zip-symlink",
                sym_entries,
                external_attrs={sym_name: (stat.S_IFLNK | 0o777) << 16},
            ),
            "symlink",
        )

    def test_windows_elf_and_jar_magic_rejected(self) -> None:
        elf_in_win = _default_windows_entries()
        for e in elf_in_win:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/xbeichen.exe":
                e.data = _make_dummy_elf(62)
        self._assert_rejected(self._verify_entries("elf-in-win", elf_in_win), "elf")

        jar_in_win = _default_windows_entries()
        for e in jar_in_win:
            if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/plugins/xb_perms.dll":
                e.data = b"PK\x03\x04fakejar"
        self._assert_rejected(self._verify_entries("jar-in-win", jar_in_win), "zip/jar")

    def test_windows_zip_backslash_and_nul_rejected_with_win32_sep(self) -> None:
        from unittest import mock

        def win32_sanitize(filename: str) -> str:
            null_byte = filename.find("\x00")
            if null_byte >= 0:
                filename = filename[:null_byte]
            return filename.replace("\\", "/")

        for label, bad_name in (
            ("winsep-backslash", f"{DEFAULT_TEST_WINDOWS_BUNDLE}\\evil.txt"),
            ("winsep-nul", f"{DEFAULT_TEST_WINDOWS_BUNDLE}/evil\x00.txt"),
        ):
            with self.subTest(case=label):
                with mock.patch("zipfile._sanitize_filename", side_effect=win32_sanitize):
                    entries = _default_windows_entries()
                    entries.append(SyntheticEntry(bad_name, data=b"x"))
                    self._assert_rejected(
                        self._verify_entries(label, entries),
                        "unsafe characters",
                    )

        # Also reject unsafe paths hidden in Info-ZIP Unicode Path (0x7075) extra fields.
        out_dir = self._next_dir("zip-0x7075-backslash")
        os.makedirs(out_dir, exist_ok=True)
        archive_path = os.path.join(out_dir, f"{DEFAULT_TEST_WINDOWS_BUNDLE}.zip")
        import zlib

        base_name = f"{DEFAULT_TEST_WINDOWS_BUNDLE}/safe.txt"
        bad_uni = f"{DEFAULT_TEST_WINDOWS_BUNDLE}\\evil.txt".encode("utf-8")
        crc = zlib.crc32(base_name.encode("ascii")) & 0xFFFFFFFF
        payload = struct.pack("<BL", 1, crc) + bad_uni
        extra = struct.pack("<HH", 0x7075, len(payload)) + payload
        with zipfile.ZipFile(archive_path, mode="w", compression=zipfile.ZIP_DEFLATED) as zf:
            for ent in _default_windows_entries():
                zi = zipfile.ZipInfo(filename=ent.name)
                zi.orig_filename = ent.name
                zi.filename = ent.name
                zi.compress_type = zipfile.ZIP_DEFLATED
                zf.writestr(zi, b"" if ent.entry_type == tarfile.DIRTYPE else ent.data)
            zi_bad = zipfile.ZipInfo(filename=base_name)
            zi_bad.extra = extra
            zf.writestr(zi_bad, b"x")
        sums_path = os.path.join(out_dir, "SHA256SUMS")
        with open(sums_path, "w", encoding="ascii", newline="\n") as fh:
            fh.write(f"{_sha256_file(archive_path)}  {DEFAULT_TEST_WINDOWS_BUNDLE}.zip\n")
        self._assert_rejected(
            verify_zip_archive(archive_path, sums_path=sums_path, check_pe=True, verify_sums=True, plugin_set="priority"),
            "unsafe characters",
        )

    def test_find_bash_executable_skips_windows_wsl_stub(self) -> None:
        from unittest import mock

        wsl_stub = r"C:\Windows\System32\bash.exe"
        git_exe = r"C:\Program Files\Git\cmd\git.exe"
        git_bash = r"C:\Program Files\Git\bin\bash.exe"
        with (
            mock.patch.object(os, "name", "nt"),
            mock.patch("shutil.which", side_effect=lambda cmd: wsl_stub if cmd == "bash" else (git_exe if cmd == "git" else None)),
            mock.patch.object(os.path, "isfile", side_effect=lambda p: p.replace("/", "\\").lower() == git_bash.lower()),
            mock.patch.object(os.path, "abspath", side_effect=lambda p: p),
            mock.patch.object(os.path, "dirname", side_effect=lambda p: p.rsplit("\\", 1)[0] if "\\" in p else p),
            mock.patch.object(os.path, "join", side_effect=lambda *parts: "\\".join(parts)),
            mock.patch.object(os.path, "normcase", side_effect=lambda p: p.lower()),
            mock.patch.dict(os.environ, {}, clear=True),
            mock.patch(f"{__name__}._bash_supports_v4", return_value=True),
        ):
            self.assertEqual(_find_bash_executable(), git_bash)

        with (
            mock.patch.object(os, "name", "nt"),
            mock.patch("shutil.which", side_effect=lambda cmd: wsl_stub if cmd == "bash" else None),
            mock.patch.object(os.path, "isfile", return_value=False),
            mock.patch.dict(os.environ, {}, clear=True),
        ):
            self.assertIsNone(_find_bash_executable())

    def test_windows_sha256sums_mismatch_rejected(self) -> None:
        bad_digest = ("0" * 64 + f"  {DEFAULT_TEST_WINDOWS_BUNDLE}.zip\n").encode("ascii")
        self._assert_rejected(
            self._verify_entries("win-sums-mismatch", _default_windows_entries(), sums_override=bad_digest),
            "mismatch",
        )

    def test_windows_license_awslc_sections_validated(self) -> None:
        from unittest import mock

        mit_prefix = "MIT License\n\nCopyright (c) 2026 XBeichen Contributors\n"
        fake_notice = "Synthetic Notice\nAll Rights Reserved. \n"
        sample_email = "".join(["example-author", "@", "example", ".invalid"])
        sample_dual = "".join(["GNU ", "General Public ", "License", " Version 2"])
        fake_lic = (
            "Synthetic Third-Party License\n"
            f"Contact: {sample_email}\n"
            f"Dual-licensed with {sample_dual}; BSD-3-Clause elected.\n"
        )
        fake_notice_sha = hashlib.sha256(fake_notice.replace("\n", "\r\n").encode()).hexdigest()
        fake_lic_sha = hashlib.sha256(fake_lic.replace("\n", "\r\n").encode()).hexdigest()

        self._assert_rejected(
            self._verify_entries(
                "win-lic-missing-awslc",
                _default_windows_entries(),
                require_awslc_notices=True,
            ),
            "missing appended aws-lc",
        )

        with (
            mock.patch(f"{__name__}.AWSLC_WINDOWS_NOTICE_SHA256", fake_notice_sha),
            mock.patch(f"{__name__}.AWSLC_WINDOWS_LICENSE_SHA256", fake_lic_sha),
        ):
            crlf_entries = _default_windows_entries()
            for e in crlf_entries:
                if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/LICENSE":
                    e.data = (
                        mit_prefix
                        + AWSLC_NOTICE_HEADER
                        + fake_notice.replace("\n", "\r\n")
                        + AWSLC_LICENSE_HEADER
                        + fake_lic.replace("\n", "\r\n")
                    ).encode("utf-8")
            ok_rep = self._verify_entries(
                "win-lic-awslc-crlf",
                crlf_entries,
                require_awslc_notices=True,
            )
            self.assertTrue(ok_rep.ok, ok_rep.issues)
            for entry in crlf_entries:
                if entry.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/LICENSE":
                    entry.data = entry.data.replace(b"\r\n", b"\n", 1)
            self._assert_rejected(
                self._verify_entries("win-lic-mixed", crlf_entries, require_awslc_notices=True),
                "notice.aws-lc content does not match",
            )

            bare_cr_entries = _default_windows_entries()
            for e in bare_cr_entries:
                if e.name == f"{DEFAULT_TEST_WINDOWS_BUNDLE}/LICENSE":
                    e.data = (
                        mit_prefix
                        + AWSLC_NOTICE_HEADER
                        + fake_notice.replace("\n", "\r")
                        + AWSLC_LICENSE_HEADER
                        + fake_lic
                    ).encode("utf-8")
            self._assert_rejected(
                self._verify_entries(
                    "win-lic-awslc-bare-cr",
                    bare_cr_entries,
                    require_awslc_notices=True,
                ),
                "notice.aws-lc content does not match",
            )


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify BeichenMC release archive (Linux tar.gz ELF or Windows zip PE32+ AMD64) and stage_release.sh contracts."
    )
    parser.add_argument("--archive", help="Path to a real staged beichenmc-*.tar.gz or *.zip archive")
    parser.add_argument("--sums", help="Optional explicit path to SHA256SUMS (default: sibling of --archive)")
    parser.add_argument(
        "--stage-script",
        default=DEFAULT_STAGE_SCRIPT,
        help="Path to tools/stage_release.sh (default: repo tools/stage_release.sh)",
    )
    parser.add_argument(
        "--plugin-set",
        default="full",
        choices=("full", "priority"),
        help="Plugin bundling policy to enforce: full (default, 27 plugins) or priority (14 Tier-1 plugins)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run stdlib unittest negative-mutation checks without executing packaged binaries",
    )
    parser.add_argument(
        "--print-schema",
        action="store_true",
        help="Print the verifier JSON schema and exit",
    )
    args = parser.parse_args(argv)

    if args.print_schema:
        print(json.dumps(VERIFIER_SCHEMA, indent=2, sort_keys=True))
        return 0

    run_self = args.self_test or not args.archive
    ok = True

    if run_self:
        ReleaseArchiveSelfTest.STAGE_SCRIPT = os.path.abspath(args.stage_script)
        loader = unittest.defaultTestLoader
        suite = unittest.TestSuite(
            [
                loader.loadTestsFromTestCase(ReleaseArchiveSelfTest),
                loader.loadTestsFromTestCase(WindowsReleaseArchiveSelfTest),
            ]
        )
        result = unittest.TextTestRunner(stream=sys.stdout, verbosity=2).run(suite)
        if not result.wasSuccessful():
            ok = False

    if args.archive:
        if args.archive.endswith(".zip"):
            with tempfile.TemporaryDirectory(prefix="beichen-win-archive-verify-") as temp_root:
                extract_dir = os.path.join(temp_root, "extract")
                os.mkdir(extract_dir, 0o700)
                report = verify_zip_archive(
                    args.archive,
                    sums_path=args.sums,
                    extract_dir=extract_dir,
                    check_pe=True,
                    verify_sums=True,
                    plugin_set=args.plugin_set,
                    require_awslc_notices=True,
                )
                issues = report.issues
        elif args.archive.endswith(".tar.gz"):
            issues = run_full_archive_verification(
                args.archive,
                sums_path=args.sums,
                stage_script=os.path.abspath(args.stage_script),
                plugin_set=args.plugin_set,
                require_awslc_notices=True,
            )
        else:
            issues = [f"unsupported archive extension (expected .tar.gz or .zip): {args.archive}"]
        if issues:
            print(f"FAIL: release archive verification failed for {args.archive}:", file=sys.stderr)
            for item in issues:
                print(f"  - {item}", file=sys.stderr)
            ok = False
        else:
            print(f"ok: release archive verified: {args.archive}")

    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
