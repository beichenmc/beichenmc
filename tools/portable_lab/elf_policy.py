#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""ELF RELR/glibc/ldd policy, dynamic OpenSSL rejection, and release-check validators.

Pure stdlib helpers shared by tools/portable_lab/portable_lab.py and tests.
Keeps release-check parsing strict and fail-closed on skipped or unrecognized
diagnostics, dynamic OpenSSL/AWS-LC linkage, RELR relocations, GLIBC
symbol-version drift, and target mismatches.
"""

from __future__ import annotations

import re
from typing import Any, Optional

READELF_NEEDED_RE = re.compile(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]")
READELF_SONAME_RE = re.compile(r"\(SONAME\)\s+Library soname:\s+\[([^\]]+)\]")
READELF_RPATH_RE = re.compile(r"\(RPATH\)\s+Library rpath:\s+\[([^\]]+)\]")
READELF_RUNPATH_RE = re.compile(r"\(RUNPATH\)\s+Library runpath:\s+\[([^\]]+)\]")
READELF_DYN_TAG_RE = re.compile(r"^\s*0x([0-9a-fA-F]+)\s+\(([^)]*)\)\s*(.*)$")
# Standard ELF DT_RELRSZ=0x23, DT_RELR=0x24, DT_RELRENT=0x25; Android 0x6fffe000/1/3.
RELR_DYN_TAG_HEX = frozenset({0x23, 0x24, 0x25, 0x6FFFE000, 0x6FFFE001, 0x6FFFE003})
RELR_DYN_TAG_NAMES = frozenset(
    {"RELR", "RELRSZ", "RELRENT", "ANDROID_RELR", "ANDROID_RELRSZ", "ANDROID_RELRENT"}
)

# Matches `readelf -S -W` rows like `[11] .relr.dyn RELR ...`.
READELF_SECTION_RE = re.compile(r"^\s*\[\s*\d+\]\s+(\S+)\s+(\S+)\s+")
RELR_SECTION_TYPES = frozenset({"RELR", "ANDROID_RELR", "0x00000013", "0x13"})

READELF_VERNEED_NAME_RE = re.compile(r"\bName:\s+([A-Za-z0-9._+-]+)")
GLIBC_VER_RE = re.compile(r"^GLIBC_(0|[1-9]\d*)\.(0|[1-9]\d*)(?:\.(0|[1-9]\d*))?$")
OPENSSL_VER_RE = re.compile(r"^OPENSSL_(0|[1-9]\d*)\.(0|[1-9]\d*)(?:\.(0|[1-9]\d*))?$")
GLIBC_ABI_DT_RELR = "GLIBC_ABI_DT_RELR"

LDD_ARROW_RE = re.compile(r"^\s*(\S+)\s*=>\s*(.+?)(?:\s+\(0x[0-9a-fA-F]+\))?\s*$")
LDD_DIRECT_RE = re.compile(r"^\s*(\S+)\s+\(0x[0-9a-fA-F]+\)\s*$")
LDD_STATIC_RE = re.compile(r"^\s*statically linked\s*$")

# Any dynamic OpenSSL or dynamic AWS-LC SONAME is forbidden under static AWS-LC policy.
DYNAMIC_OPENSSL_OR_AWSLC_RE = re.compile(
    r"^(?:lib(?:ssl|crypto)(?:[-_][A-Za-z0-9.+_-]+)?\.so(?:\.[A-Za-z0-9.+_-]+)*|"
    r"libanomaly_awslc(?:_[A-Za-z0-9.+_-]+)?\.so(?:\.[A-Za-z0-9.+_-]+)*)$",
    re.IGNORECASE,
)

# Blood structured release-check header and positive `ok` diagnostic patterns.
BLOOD_DEV_026_HEADER_RE = re.compile(
    r"^(?P<path>\S+)\s+\((?P<art>\S+),\s+(?P<target>linux-x86_64-baseline|linux-arm64),\s+binary\)$"
)
BLOOD_DEV_026_OK_STRINGS_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[leak\]\s+no private reference in (?P<art2>\S+)'s strings$"
)
BLOOD_DEV_026_OK_DOCS_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[leak\]\s+no private reference in (?P<count>\d+) text doc\(s\)$"
)
BLOOD_DEV_026_OK_TOOLING_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[leak\]\s+docs name no unreleased tooling$"
)
BLOOD_DEV_026_OK_ISA_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[isa\]\s+zero AVX/VEX/BMI instructions \((?P<decoded>\d+) decoded\)$"
)
BLOOD_DEV_026_OK_CONTAINER_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[container\]\s+a bare built binary$"
)
BLOOD_DEV_026_OK_TARGET_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[target\]\s+(?P<target>linux-x86_64-baseline|linux-arm64)$"
)
BLOOD_DEV_026_OK_ARCH_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[arch\]\s+(?P<arch>ELF64 x86-64|ELF64 aarch64|ELF64 AArch64)$"
)
BLOOD_DEV_026_OK_INTERP_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[interp\]\s+"
    r"(?P<interp>/lib64/ld-linux-x86-64\.so\.2|/lib/ld-linux-aarch64\.so\.1)$"
)
BLOOD_DEV_026_OK_RELR_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[relr\]\s+no DT_RELR or GLIBC_ABI_DT_RELR$"
)
BLOOD_DEV_026_OK_GLIBC_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[glibc\]\s+max GLIBC "
    r"(?P<found>(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*))?) <= "
    r"(?P<limit>(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))$",
    re.ASCII,
)
BLOOD_DEV_026_OK_CPU_X86_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[cpu\]\s+boots under qemu-x86_64 -cpu (?:Nehalem|qemu64)$"
)
BLOOD_DEV_026_OK_CPU_ARM_RE = re.compile(
    r"^ok\s+(?P<art>\S+)\s+\[cpu\]\s+runs under qemu-aarch64 -L (?P<sysroot>/\S*)$"
)

TARGET_ACCEPTED_ARCHES: dict[str, frozenset[str]] = {
    "linux-x86_64-baseline": frozenset({"ELF64 x86-64"}),
    "linux-arm64": frozenset({"ELF64 aarch64", "ELF64 AArch64"}),
}
TARGET_EXPECTED_INTERP: dict[str, str] = {
    "linux-x86_64-baseline": "/lib64/ld-linux-x86-64.so.2",
    "linux-arm64": "/lib/ld-linux-aarch64.so.1",
}
MAX_GLIBC_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)$")


def is_dynamic_openssl_or_awslc_lib(soname: str) -> bool:
    """Return True if soname denotes any dynamic OpenSSL or dynamic AWS-LC library."""
    base = soname.rsplit("/", 1)[-1]
    return bool(DYNAMIC_OPENSSL_OR_AWSLC_RE.match(base))


def normalize_target(raw: str) -> tuple[str, str]:
    """Return (canonical_arch, blood_dev_target) or raise ValueError."""
    norm = raw.strip().lower()
    if norm in ("linux-x86_64", "linux-x86_64-baseline", "linux-amd64", "x86_64", "amd64"):
        return "linux-x86_64", "linux-x86_64-baseline"
    if norm in ("linux-arm64", "linux-aarch64", "arm64", "aarch64"):
        return "linux-arm64", "linux-arm64"
    raise ValueError(
        f"unsupported --target {raw!r} (expected linux-arm64 or linux-x86_64-baseline)"
    )


def validate_aarch64_sysroot(arch: str, sysroot: Optional[str]) -> Optional[str]:
    """Validate --aarch64-sysroot strictly against target architecture."""
    if arch == "linux-x86_64":
        if sysroot is not None:
            raise ValueError("--aarch64-sysroot is only valid for linux-arm64")
        return None
    if arch == "linux-arm64":
        effective = "/" if sysroot is None else sysroot.strip()
        if not effective or not effective.startswith("/"):
            raise ValueError(
                f"invalid --aarch64-sysroot {sysroot!r} (expected non-empty absolute path)"
            )
        if "\x00" in effective or "\n" in effective or "\r" in effective or any(ch.isspace() for ch in effective):
            raise ValueError(f"invalid --aarch64-sysroot {sysroot!r} (control/whitespace forbidden)")
        if effective != "/":
            effective = effective.rstrip("/") or "/"
        return effective
    raise ValueError(f"unsupported arch {arch!r}")


def parse_ver_tuple(ver_str: str) -> tuple[int, int, int]:
    parts = ver_str.split(".")
    if len(parts) == 2:
        return int(parts[0]), int(parts[1]), 0
    if len(parts) == 3:
        return int(parts[0]), int(parts[1]), int(parts[2])
    raise ValueError(f"invalid version string: {ver_str!r}")


def parse_dynamic_text(text: str) -> dict[str, list[str]]:
    """Parse `readelf -d [-W]` output, including RELR dynamic entries."""
    needed: list[str] = []
    soname: list[str] = []
    rpath: list[str] = []
    runpath: list[str] = []
    relr: list[str] = []
    for line in text.splitlines():
        for rx, target in (
            (READELF_NEEDED_RE, needed),
            (READELF_SONAME_RE, soname),
            (READELF_RPATH_RE, rpath),
            (READELF_RUNPATH_RE, runpath),
        ):
            m = rx.search(line)
            if m:
                target.append(m.group(1))
        tm = READELF_DYN_TAG_RE.match(line)
        if tm:
            tag_val = int(tm.group(1), 16)
            tag_name = tm.group(2).strip().upper()
            if tag_val in RELR_DYN_TAG_HEX or tag_name in RELR_DYN_TAG_NAMES:
                relr.append(line.strip())
    return {
        "needed": needed,
        "soname": soname,
        "rpath": rpath,
        "runpath": runpath,
        "relr": relr,
    }


def parse_sections_for_relr(text: str) -> list[str]:
    """Return any RELR sections found in `readelf -S -W` output."""
    hits: list[str] = []
    for line in text.splitlines():
        m = READELF_SECTION_RE.match(line)
        if not m:
            continue
        sec_name, sec_type = m.group(1), m.group(2)
        if sec_name in ("Name", "NULL"):
            continue
        if sec_type in RELR_SECTION_TYPES or sec_name == ".relr.dyn":
            hits.append(f"{sec_name} ({sec_type})")
    return hits


def parse_verneed_text(text: str) -> dict[str, Any]:
    """Parse `readelf --version-info` .gnu.version_r entries strictly."""
    in_verneed = False
    glibc_versions: list[tuple[int, int, int]] = []
    glibc_private = False
    glibc_abi_dt_relr = False
    glibc_unparsed_versions: list[str] = []
    openssl_versions: list[tuple[int, int, int]] = []
    other_versions: list[str] = []
    for line in text.splitlines():
        stripped = line.strip()
        if "Version needs section" in stripped:
            in_verneed = True
            continue
        if stripped.startswith("Version symbols section") or stripped.startswith(
            "Version definition section"
        ):
            in_verneed = False
            continue
        if not in_verneed:
            continue
        m = READELF_VERNEED_NAME_RE.search(stripped)
        if not m:
            continue
        ver_name = m.group(1)
        if ver_name == "GLIBC_PRIVATE":
            glibc_private = True
            continue
        if ver_name == GLIBC_ABI_DT_RELR:
            glibc_abi_dt_relr = True
            glibc_unparsed_versions.append(ver_name)
            other_versions.append(ver_name)
            continue
        gm = GLIBC_VER_RE.match(ver_name)
        if gm:
            glibc_versions.append(
                (int(gm.group(1)), int(gm.group(2)), int(gm.group(3) or "0"))
            )
            continue
        om = OPENSSL_VER_RE.match(ver_name)
        if om:
            openssl_versions.append(
                (int(om.group(1)), int(om.group(2)), int(om.group(3) or "0"))
            )
            continue
        if ver_name.startswith("GLIBC_"):
            glibc_unparsed_versions.append(ver_name)
            other_versions.append(ver_name)
        elif ver_name.startswith("OPENSSL_"):
            other_versions.append(ver_name)

    def fmt(v: Optional[tuple[int, int, int]]) -> Optional[str]:
        if v is None:
            return None
        return f"{v[0]}.{v[1]}" if v[2] == 0 else f"{v[0]}.{v[1]}.{v[2]}"

    max_glibc = max(glibc_versions) if glibc_versions else None
    max_ossl = max(openssl_versions) if openssl_versions else None
    return {
        "glibc_versions": sorted({fmt(v) for v in glibc_versions if fmt(v)}),
        "glibc_max_tuple": list(max_glibc) if max_glibc else None,
        "glibc_max": fmt(max_glibc),
        "glibc_private": glibc_private,
        "glibc_abi_dt_relr": glibc_abi_dt_relr,
        "glibc_unparsed_versions": sorted(set(glibc_unparsed_versions)),
        "openssl_versions": sorted({fmt(v) for v in openssl_versions if fmt(v)}),
        "openssl_max_tuple": list(max_ossl) if max_ossl else None,
        "openssl_max": fmt(max_ossl),
        "other_unparsed_versions": sorted(set(other_versions)),
    }


def parse_ldd_output(text: str) -> dict[str, Any]:
    """Parse `ldd` output, tracking missing libraries and unrecognized lines."""
    entries: list[dict[str, str]] = []
    missing: list[str] = []
    unrecognized: list[str] = []
    statically_linked = False
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if LDD_STATIC_RE.match(line):
            statically_linked = True
            continue
        ma = LDD_ARROW_RE.match(line)
        if ma:
            soname, dest = ma.group(1), ma.group(2).strip()
            entries.append({"name": soname, "resolved": dest})
            if dest == "not found":
                missing.append(soname)
            continue
        md = LDD_DIRECT_RE.match(line)
        if md:
            entries.append({"name": md.group(1), "resolved": md.group(1)})
            continue
        unrecognized.append(line[:200])
    return {
        "entries": entries,
        "missing": missing,
        "unrecognized": unrecognized,
        "statically_linked": statically_linked,
    }


def detect_relr_issues(
    rel_name: str,
    dyn: dict[str, list[str]],
    relr_sections: list[str],
    verneed: dict[str, Any],
) -> list[str]:
    """Return explicit failure messages for any packed-relocation (RELR) indicator."""
    issues: list[str] = []
    if dyn.get("relr"):
        issues.append(f"{rel_name}: packed relocations (DT_RELR/RELRSZ/RELRENT) forbidden: {dyn['relr']}")
    if relr_sections:
        issues.append(f"{rel_name}: packed relocation section(s) (SHT_RELR) forbidden: {relr_sections}")
    if verneed.get("glibc_abi_dt_relr"):
        issues.append(f"{rel_name}: GLIBC_ABI_DT_RELR symbol-version requirement forbidden")
    return issues


def match_026_header_line(
    line: str,
    allowed_artifacts: frozenset[str],
    *,
    expected_target: Optional[str] = None,
) -> bool:
    """Validate the 0.0.26 `blood-dev release-check` single-asset header line."""
    m = BLOOD_DEV_026_HEADER_RE.match(line)
    if not m:
        return False
    if m.group("path") not in allowed_artifacts or m.group("art") not in allowed_artifacts:
        return False
    if expected_target is not None and m.group("target") != expected_target:
        return False
    return True


def match_026_ok_line(
    line: str,
    allowed_artifacts: frozenset[str],
    *,
    expected_target: Optional[str] = None,
    max_glibc_str: Optional[str] = None,
    aarch64_sysroot: Optional[str] = None,
) -> bool:
    """Strictly validate positive `ok` lines emitted by blood-dev 0.0.26."""
    m = BLOOD_DEV_026_OK_STRINGS_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and m.group("art2") in allowed_artifacts
    m = BLOOD_DEV_026_OK_DOCS_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and int(m.group("count")) >= 0
    m = BLOOD_DEV_026_OK_TOOLING_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts
    m = BLOOD_DEV_026_OK_ISA_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and int(m.group("decoded")) >= 1
    m = BLOOD_DEV_026_OK_CONTAINER_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts
    m = BLOOD_DEV_026_OK_TARGET_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and (
            expected_target is None or m.group("target") == expected_target
        )
    m = BLOOD_DEV_026_OK_ARCH_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and (
            expected_target is None or m.group("arch") in TARGET_ACCEPTED_ARCHES[expected_target]
        )
    m = BLOOD_DEV_026_OK_INTERP_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and (
            expected_target is None or m.group("interp") == TARGET_EXPECTED_INTERP[expected_target]
        )
    m = BLOOD_DEV_026_OK_RELR_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts
    m = BLOOD_DEV_026_OK_GLIBC_RE.match(line)
    if m:
        if m.group("art") not in allowed_artifacts:
            return False
        found_t = parse_ver_tuple(m.group("found"))
        limit_t = parse_ver_tuple(m.group("limit"))
        if found_t > limit_t:
            return False
        if max_glibc_str is not None:
            if not MAX_GLIBC_RE.match(max_glibc_str.strip()):
                return False
            max_t = parse_ver_tuple(max_glibc_str.strip())
            if limit_t > max_t or found_t > max_t:
                return False
        return True
    m = BLOOD_DEV_026_OK_CPU_X86_RE.match(line)
    if m:
        return m.group("art") in allowed_artifacts and expected_target in (
            None,
            "linux-x86_64-baseline",
        )
    m = BLOOD_DEV_026_OK_CPU_ARM_RE.match(line)
    if m:
        if m.group("art") not in allowed_artifacts:
            return False
        if expected_target not in (None, "linux-arm64"):
            return False
        expected_root = "/" if aarch64_sysroot is None else (aarch64_sysroot.rstrip("/") or "/")
        actual_root = m.group("sysroot").rstrip("/") or "/"
        return actual_root == expected_root
    return False
