#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Offline unit and CLI integration tests for release_check_candidate.sh & elf_policy.

All fixtures and tool shims live strictly inside temporary directories and are
deleted on teardown. Zero Blood compiler calls, zero network access, zero
private paths or run identifiers.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import textwrap
from typing import Any, Optional
import unittest

REPO_ROOT = Path(__file__).resolve().parents[1]
TOOLS_DIR = REPO_ROOT / "tools"
PORTABLE_LAB_DIR = TOOLS_DIR / "portable_lab"
RELEASE_CHECK_SH = TOOLS_DIR / "release_check_candidate.sh"

for p in (str(TOOLS_DIR), str(PORTABLE_LAB_DIR)):
    if p not in sys.path:
        sys.path.insert(0, p)

import elf_policy as ep  # noqa: E402
import portable_lab as pl  # noqa: E402
import test_release_archive as repo_archive  # noqa: E402

SYNTH_HOME = "".join(["/ho", "me/builder/src/main.c"])
SYNTH_AWSLC_RUNNER_HOME = "".join(["/ho", "me/runner/work/awslc/awslc/.build/src/aws-lc/crypto/asn1/a_bitstr.c"])
SYNTH_MAC = "".join(["/Us", "ers/alice/work"])
MOJANG_URL = "https://api.mojang.com/users/profiles/minecraft"
MOJANG_PATH = "/users/profiles/minecraft/"
RUN_PORTABLE_LAB_SH = PORTABLE_LAB_DIR / "run_portable_lab.sh"

ARM64_XBEICHEN_AWSLC_OK = (
    "ok    xbeichen [target] linux-arm64\n"
    "ok    xbeichen [arch] ELF64 aarch64\n"
    "ok    xbeichen [interp] /lib/ld-linux-aarch64.so.1\n"
    "ok    xbeichen [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen [glibc] max GLIBC 2.38 <= 2.38\n"
    "ok    xbeichen [deps] 4 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xbeichen [cpu] runs under qemu-aarch64 -L /\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)

ARM64_PROXY_AWSLC_FP = (
    "ok    xbeichen_proxy [target] linux-arm64\n"
    "ok    xbeichen_proxy [arch] ELF64 aarch64\n"
    "ok    xbeichen_proxy [interp] /lib/ld-linux-aarch64.so.1\n"
    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
    "ok    xbeichen_proxy [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen_proxy [glibc] max GLIBC 2.38 <= 2.38\n"
    "ok    xbeichen_proxy [deps] 1 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xbeichen_proxy [cpu] runs under qemu-aarch64 -L /\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

ARM64_PROXY_AWSLC_OK = (
    "ok    xbeichen_proxy [target] linux-arm64\n"
    "ok    xbeichen_proxy [arch] ELF64 aarch64\n"
    "ok    xbeichen_proxy [interp] /lib/ld-linux-aarch64.so.1\n"
    "ok    xbeichen_proxy [leak] no private reference in xbeichen_proxy's strings\n"
    "ok    xbeichen_proxy [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen_proxy [glibc] max GLIBC 2.34 <= 2.38\n"
    "ok    xbeichen_proxy [deps] 4 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xbeichen_proxy [cpu] runs under qemu-aarch64 -L /\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)

X86_XBEICHEN_AWSLC_OK = (
    "ok    xbeichen [container] a bare built binary\n"
    "ok    xbeichen [leak] no private reference in xbeichen's strings\n"
    "ok    xbeichen [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen [leak] docs name no unreleased tooling\n"
    "ok    xbeichen [target] linux-x86_64-baseline\n"
    "ok    xbeichen [arch] ELF64 x86-64\n"
    "ok    xbeichen [interp] /lib64/ld-linux-x86-64.so.2\n"
    "ok    xbeichen [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen [glibc] max GLIBC 2.38 <= 2.38\n"
    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (5579977 decoded)\n"
    "ok    xbeichen [deps] 4 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)

X86_PROXY_AWSLC_FP = (
    "ok    xbeichen_proxy [container] a bare built binary\n"
    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
    "ok    xbeichen_proxy [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen_proxy [leak] docs name no unreleased tooling\n"
    "ok    xbeichen_proxy [target] linux-x86_64-baseline\n"
    "ok    xbeichen_proxy [arch] ELF64 x86-64\n"
    "ok    xbeichen_proxy [interp] /lib64/ld-linux-x86-64.so.2\n"
    "ok    xbeichen_proxy [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen_proxy [glibc] max GLIBC 2.34 <= 2.38\n"
    "ok    xbeichen_proxy [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
    "ok    xbeichen_proxy [deps] 2 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

X86_PROXY_AWSLC_OK = (
    "ok    xbeichen_proxy [container] a bare built binary\n"
    "ok    xbeichen_proxy [leak] no private reference in xbeichen_proxy's strings\n"
    "ok    xbeichen_proxy [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen_proxy [leak] docs name no unreleased tooling\n"
    "ok    xbeichen_proxy [target] linux-x86_64-baseline\n"
    "ok    xbeichen_proxy [arch] ELF64 x86-64\n"
    "ok    xbeichen_proxy [interp] /lib64/ld-linux-x86-64.so.2\n"
    "ok    xbeichen_proxy [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen_proxy [glibc] max GLIBC 2.34 <= 2.38\n"
    "ok    xbeichen_proxy [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
    "ok    xbeichen_proxy [deps] 4 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)

ARM64_XBEICHEN_026 = (
    "ok    xbeichen [target] linux-arm64\n"
    "ok    xbeichen [arch] ELF64 aarch64\n"
    "ok    xbeichen [interp] /lib/ld-linux-aarch64.so.1\n"
    "ok    xbeichen [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen [glibc] max GLIBC 2.38 <= 2.38\n"
    "FAIL  xbeichen [deps] DT_NEEDED names libcrypto.so.3, "
    "which is not a system library a portable asset may need\n"
    "ok    xbeichen [cpu] runs under qemu-aarch64 -L /\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

ARM64_PROXY_026 = (
    "ok    xbeichen_proxy [target] linux-arm64\n"
    "ok    xbeichen_proxy [arch] ELF64 aarch64\n"
    "ok    xbeichen_proxy [interp] /lib/ld-linux-aarch64.so.1\n"
    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
    "ok    xbeichen_proxy [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen_proxy [glibc] max GLIBC 2.34 <= 2.38\n"
    "FAIL  xbeichen_proxy [deps] DT_NEEDED names libssl.so.3, "
    "which is not a system library a portable asset may need\n"
    "ok    xbeichen_proxy [cpu] runs under qemu-aarch64 -L /\n"
    "blood-dev release-check: FAILED: 2 failing check(s), 0 skipped; do not upload\n"
)

ARM64_PREGEN_026 = (
    "ok    xb_pregen [target] linux-arm64\n"
    "ok    xb_pregen [arch] ELF64 aarch64\n"
    "ok    xb_pregen [interp] /lib/ld-linux-aarch64.so.1\n"
    "ok    xb_pregen [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xb_pregen [glibc] max GLIBC 2.38 <= 2.38\n"
    "ok    xb_pregen [cpu] runs under qemu-aarch64 -L /\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)

X86_XBEICHEN_026 = (
    "ok    xbeichen [container] a bare built binary\n"
    "ok    xbeichen [leak] no private reference in xbeichen's strings\n"
    "ok    xbeichen [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen [leak] docs name no unreleased tooling\n"
    "ok    xbeichen [target] linux-x86_64-baseline\n"
    "ok    xbeichen [arch] ELF64 x86-64\n"
    "ok    xbeichen [interp] /lib64/ld-linux-x86-64.so.2\n"
    "ok    xbeichen [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen [glibc] max GLIBC 2.38 <= 2.38\n"
    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (5579977 decoded)\n"
    "FAIL  xbeichen [deps] DT_NEEDED names libcrypto.so.3, "
    "which is not a system library a portable asset may need\n"
    "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

X86_PROXY_026 = (
    "ok    xbeichen_proxy [container] a bare built binary\n"
    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
    "ok    xbeichen_proxy [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen_proxy [leak] docs name no unreleased tooling\n"
    "ok    xbeichen_proxy [target] linux-x86_64-baseline\n"
    "ok    xbeichen_proxy [arch] ELF64 x86-64\n"
    "ok    xbeichen_proxy [interp] /lib64/ld-linux-x86-64.so.2\n"
    "ok    xbeichen_proxy [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xbeichen_proxy [glibc] max GLIBC 2.34 <= 2.38\n"
    "ok    xbeichen_proxy [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
    "FAIL  xbeichen_proxy [deps] DT_NEEDED names libssl.so.3, "
    "which is not a system library a portable asset may need\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "blood-dev release-check: FAILED: 2 failing check(s), 0 skipped; do not upload\n"
)

X86_PREGEN_026 = (
    "ok    xb_pregen [container] a bare built binary\n"
    "ok    xb_pregen [leak] no private reference in xb_pregen's strings\n"
    "ok    xb_pregen [leak] no private reference in 0 text doc(s)\n"
    "ok    xb_pregen [leak] docs name no unreleased tooling\n"
    "ok    xb_pregen [target] linux-x86_64-baseline\n"
    "ok    xb_pregen [arch] ELF64 x86-64\n"
    "ok    xb_pregen [interp] /lib64/ld-linux-x86-64.so.2\n"
    "ok    xb_pregen [relr] no DT_RELR or GLIBC_ABI_DT_RELR\n"
    "ok    xb_pregen [glibc] max GLIBC 2.38 <= 2.38\n"
    "ok    xb_pregen [isa] zero AVX/VEX/BMI instructions (1078619 decoded)\n"
    "ok    xb_pregen [deps] 2 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "ok    xb_pregen [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xb_pregen [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)


def _elf64_stub(machine: int, payload: bytes = b"") -> bytes:
    hdr = bytearray(64)
    hdr[0:4] = b"\x7fELF"
    hdr[4] = 2  # ELFCLASS64
    hdr[5] = 1  # ELFDATA2LSB
    hdr[6] = 1  # EV_CURRENT
    struct.pack_into("<H", hdr, 16, 3)  # ET_DYN
    struct.pack_into("<H", hdr, 18, machine)
    struct.pack_into("<I", hdr, 20, 1)  # EV_CURRENT
    return bytes(hdr) + payload


def _make_mojang_proof() -> dict[str, Any]:
    raw = _elf64_stub(183, b"\x00" + MOJANG_URL.encode("ascii") + b"\x00" + MOJANG_PATH.encode("ascii") + b"\x00")
    strings_text = f"{MOJANG_URL}\n{MOJANG_PATH}\n"
    return pl.build_binary_users_proof(raw, strings_text=strings_text, forbidden_local_paths=())


def _write_exec(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class TestElfPolicyUnit(unittest.TestCase):
    def test_relr_dynamic_section_and_verneed_detection(self) -> None:
        clean_dyn = (
            " 0x0000000000000001 (NEEDED)  Shared library: [libc.so.6]\n"
            " 0x0000000000000019 (INIT_ARRAY) 0x24\n"
        )
        parsed_clean = ep.parse_dynamic_text(clean_dyn)
        self.assertEqual(parsed_clean["needed"], ["libc.so.6"])
        self.assertEqual(parsed_clean["relr"], [])

        relr_cases = (
            ("DT_RELR", " 0x0000000000000024 (RELR) 0x1000\n"),
            ("DT_RELRSZ", " 0x0000000000000023 (RELRSZ) 8 (bytes)\n"),
            ("DT_RELRENT", " 0x0000000000000025 (RELRENT) 8 (bytes)\n"),
            ("unknown_hex_24", " 0x0000000000000024 (unknown) 0x1000\n"),
            ("android_relr", " 0x000000006fffe001 (ANDROID_RELR) 0x1000\n"),
        )
        for label, line in relr_cases:
            with self.subTest(relr_dyn=label):
                dyn = ep.parse_dynamic_text(clean_dyn + line)
                self.assertEqual(len(dyn["relr"]), 1, dyn)
                issues = ep.detect_relr_issues("xbeichen", dyn, [], {"glibc_abi_dt_relr": False})
                self.assertTrue(any("DT_RELR" in m for m in issues), issues)

        clean_sec = (
            "  [ 0] NULL 0000000000000000\n"
            "  [ 9] .rela.dyn RELA 0000000000000b58\n"
        )
        self.assertEqual(ep.parse_sections_for_relr(clean_sec), [])
        for label, row in (
            ("type_RELR", "  [10] .custom RELR 0000000000000b58\n"),
            ("name_relr_dyn", "  [10] .relr.dyn PROGBITS 0000000000000b58\n"),
            ("hex_sht_relr", "  [10] .packed 0x00000013 0000000000000b58\n"),
        ):
            with self.subTest(relr_sec=label):
                hits = ep.parse_sections_for_relr(clean_sec + row)
                self.assertEqual(len(hits), 1, hits)
                issues = ep.detect_relr_issues("xbeichen", parsed_clean, hits, {"glibc_abi_dt_relr": False})
                self.assertTrue(any("SHT_RELR" in m for m in issues), issues)

        verneed_relr = (
            "Version needs section '.gnu.version_r' contains 1 entries:\n"
            "  0x0000: Version: 1  File: libc.so.6  Cnt: 2\n"
            "  0x0010:   Name: GLIBC_2.36  Flags: none  Version: 2\n"
            "  0x0020:   Name: GLIBC_ABI_DT_RELR  Flags: none  Version: 3\n"
        )
        vn = ep.parse_verneed_text(verneed_relr)
        self.assertTrue(vn["glibc_abi_dt_relr"])
        self.assertIn("GLIBC_ABI_DT_RELR", vn["glibc_unparsed_versions"])
        self.assertEqual(vn["glibc_max"], "2.36")
        issues = ep.detect_relr_issues("xbeichen", parsed_clean, [], vn)
        self.assertTrue(any("GLIBC_ABI_DT_RELR" in m for m in issues), issues)

        verneed_unknown = (
            "Version needs section '.gnu.version_r' contains 1 entries:\n"
            "  0x0010:   Name: GLIBC_ABI_UNKNOWN  Flags: none  Version: 2\n"
        )
        vn_unk = ep.parse_verneed_text(verneed_unknown)
        self.assertFalse(vn_unk["glibc_abi_dt_relr"])
        self.assertEqual(vn_unk["glibc_unparsed_versions"], ["GLIBC_ABI_UNKNOWN"])

    def test_ldd_unrecognized_and_static_parsing(self) -> None:
        parsed = ep.parse_ldd_output(
            "\tlinux-vdso.so.1 (0x00007fff)\n"
            "\tlibssl.so.3 => not found\n"
            "\t/lib/ld-linux-aarch64.so.1 (0x00007f00)\n"
            "\tnot a dynamic executable\n"
        )
        self.assertEqual(parsed["missing"], ["libssl.so.3"])
        self.assertEqual(parsed["unrecognized"], ["not a dynamic executable"])
        self.assertFalse(parsed["statically_linked"])

        static_parsed = ep.parse_ldd_output("\tstatically linked\n")
        self.assertTrue(static_parsed["statically_linked"])
        self.assertEqual(static_parsed["unrecognized"], [])

    def test_target_and_sysroot_validation(self) -> None:
        self.assertEqual(ep.normalize_target("linux-arm64"), ("linux-arm64", "linux-arm64"))
        self.assertEqual(ep.normalize_target("linux-aarch64"), ("linux-arm64", "linux-arm64"))
        self.assertEqual(
            ep.normalize_target("linux-x86_64-baseline"),
            ("linux-x86_64", "linux-x86_64-baseline"),
        )
        self.assertEqual(
            ep.normalize_target("linux-x86_64"),
            ("linux-x86_64", "linux-x86_64-baseline"),
        )
        with self.assertRaises(ValueError):
            ep.normalize_target("darwin-arm64")

        self.assertEqual(ep.validate_aarch64_sysroot("linux-arm64", None), "/")
        self.assertEqual(ep.validate_aarch64_sysroot("linux-arm64", "/opt/sysroot/"), "/opt/sysroot")
        self.assertIsNone(ep.validate_aarch64_sysroot("linux-x86_64", None))
        with self.assertRaises(ValueError):
            ep.validate_aarch64_sysroot("linux-x86_64", "/")
        with self.assertRaises(ValueError):
            ep.validate_aarch64_sysroot("linux-arm64", "relative/sysroot")

    def test_dynamic_openssl_and_awslc_soname_detection(self) -> None:
        for bad in (
            "libssl.so",
            "libssl.so.3",
            "libssl.so.1.1",
            "libssl-3.so",
            "libcrypto.so",
            "libcrypto.so.3",
            "libcrypto.so.3t64",
            "libanomaly_awslc_ssl.so",
            "libanomaly_awslc_crypto.so",
            "/opt/lib/libcrypto.so.3",
        ):
            with self.subTest(bad=bad):
                self.assertTrue(ep.is_dynamic_openssl_or_awslc_lib(bad))
        for ok in (
            "libc.so.6",
            "libm.so.6",
            "libdl.so.2",
            "libpthread.so.0",
            "librt.so.1",
            "libgcc_s.so.1",
            "libcrypt.so.1",
            "ld-linux-x86-64.so.2",
            "ld-linux-aarch64.so.1",
        ):
            with self.subTest(ok=ok):
                self.assertFalse(ep.is_dynamic_openssl_or_awslc_lib(ok))


class TestAuthenticTranscriptsAndNegatives(unittest.TestCase):
    def test_authentic_arm64_legacy_openssl_rejected_and_awslc_replay(self) -> None:
        proof = _make_mojang_proof()
        # Legacy dynamic OpenSSL 3 transcripts MUST be rejected across all profiles.
        leg_main = pl.classify_blood_dev_output(
            artifact_name="xbeichen",
            is_awslc_app=True,
            is_proxy_app=False,
            exit_code=1,
            combined_output=ARM64_XBEICHEN_026,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=["libcrypto.so.3", "libssl.so.3"],
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        self.assertEqual(leg_main["status"], "unclassified_failure", leg_main)
        self.assertEqual(len(leg_main["rejected_dynamic_openssl"]), 1)

        leg_proxy = pl.classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_awslc_app=True,
            is_proxy_app=True,
            exit_code=1,
            combined_output=ARM64_PROXY_026,
            binary_mojang_users_hits=[MOJANG_URL, MOJANG_PATH],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=["libcrypto.so.3", "libssl.so.3"],
            binary_private_path_hits=[],
            binary_users_proof=proof,
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        self.assertEqual(leg_proxy["status"], "unclassified_failure", leg_proxy)
        self.assertEqual(len(leg_proxy["rejected_dynamic_openssl"]), 1)

        # Clean AWS-LC ARM64 replay with proxy Mojang FP only: awslc PASS (0), strict/both HOLD (10).
        r_main = pl.classify_blood_dev_output(
            artifact_name="xbeichen",
            is_awslc_app=True,
            is_proxy_app=False,
            exit_code=0,
            combined_output=ARM64_XBEICHEN_AWSLC_OK,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        r_main["artifact"] = "xbeichen"
        self.assertEqual(r_main["status"], "pass", r_main)

        r_proxy = pl.classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_awslc_app=True,
            is_proxy_app=True,
            exit_code=1,
            combined_output=ARM64_PROXY_AWSLC_FP,
            binary_mojang_users_hits=[MOJANG_URL, MOJANG_PATH],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            binary_private_path_hits=[],
            binary_users_proof=proof,
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        r_proxy["artifact"] = "xbeichen_proxy"
        self.assertEqual(r_proxy["status"], "classified_blockers_only", r_proxy)
        self.assertEqual(r_proxy["rejected_dynamic_openssl"], [])
        self.assertEqual(len(r_proxy["classified_mojang_users_fp"]), 1)

        # Without complete proof, ARM64 proxy /users/p MUST fail closed.
        r_proxy_noproof = pl.classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_awslc_app=True,
            is_proxy_app=True,
            exit_code=1,
            combined_output=ARM64_PROXY_AWSLC_FP,
            binary_mojang_users_hits=[MOJANG_URL, MOJANG_PATH],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        self.assertEqual(r_proxy_noproof["status"], "unclassified_failure")

        r_pregen = pl.classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_awslc_app=False,
            is_proxy_app=False,
            exit_code=0,
            combined_output=ARM64_PREGEN_026,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        r_pregen["artifact"] = "xb_pregen"
        self.assertEqual(r_pregen["status"], "pass", r_pregen)

        apps = [
            {"name": "xbeichen", "kind": "app_awslc", "dynamic_openssl_needed": [], "static_awslc_evidence": {"detected": True}},
            {"name": "xbeichen_proxy", "kind": "app_awslc", "dynamic_openssl_needed": [], "static_awslc_evidence": {"detected": True}},
            {"name": "xb_pregen", "kind": "app_pure", "dynamic_openssl_needed": [], "static_awslc_evidence": {"detected": False}},
        ]
        bd = [r_main, r_proxy, r_pregen]
        v_awslc = pl.evaluate_profiles(
            profile="awslc",
            common_issues=[],
            app_reports=apps,
            plugin_reports=[],
            blood_dev_reports=bd,
        )
        self.assertEqual(v_awslc["exit_code"], pl.EXIT_OK)
        self.assertEqual(v_awslc["awslc_verdict"], "PASS")
        self.assertEqual(v_awslc["strict_verdict"], "HOLD")

        v_strict = pl.evaluate_profiles(
            profile="strict",
            common_issues=[],
            app_reports=apps,
            plugin_reports=[],
            blood_dev_reports=bd,
        )
        self.assertEqual(v_strict["exit_code"], pl.EXIT_STRICT_HOLD)

    def test_classifier_rejects_skipped_unrecognized_glibc_and_target_mismatch(self) -> None:
        bad_pregen_cases = (
            ("glibc_gt_limit", "ok    xb_pregen [glibc] max GLIBC 2.39 <= 2.38\n", "2.38", "linux-arm64", "/"),
            ("glibc_limit_gt_requested", "ok    xb_pregen [glibc] max GLIBC 2.39 <= 2.39\n", "2.38", "linux-arm64", "/"),
            ("glibc_above_custom_max", "ok    xb_pregen [glibc] max GLIBC 2.38 <= 2.38\n", "2.34", "linux-arm64", "/"),
            ("arm_sysroot_mismatch", "ok    xb_pregen [cpu] runs under qemu-aarch64 -L /other\n", "2.38", "linux-arm64", "/"),
            ("x86_cpu_on_arm", "ok    xb_pregen [cpu] boots under qemu-x86_64 -cpu Nehalem\n", "2.38", "linux-arm64", "/"),
            ("arm_cpu_on_x86", "ok    xb_pregen [cpu] runs under qemu-aarch64 -L /\n", "2.38", "linux-x86_64-baseline", None),
            ("wrong_target_tag", "ok    xb_pregen [target] linux-x86_64-baseline\n", "2.38", "linux-arm64", "/"),
            ("wrong_arch_tag", "ok    xb_pregen [arch] ELF64 x86-64\n", "2.38", "linux-arm64", "/"),
            ("wrong_interp_tag", "ok    xb_pregen [interp] /lib64/ld-linux-x86-64.so.2\n", "2.38", "linux-arm64", "/"),
            ("unknown_ok_tag", "ok    xb_pregen [mystery] looks fine\n", "2.38", "linux-arm64", "/"),
            ("note_diagnostic", "NOTE  xb_pregen [cpu] qemu missing\n", "2.38", "linux-arm64", "/"),
            ("skip_diagnostic", "SKIP  xb_pregen [relr] skipped\n", "2.38", "linux-arm64", "/"),
            ("dispatched_vex_warn", "WARN  xb_pregen [isa] dispatched AVX2/VEX/BMI warning\n", "2.38", "linux-x86_64-baseline", None),
            ("random_line", "unrecognized tool output here\n", "2.38", "linux-arm64", "/"),
            ("bad_header_target", "xb_pregen  (xb_pregen, linux-x86_64-baseline, binary)\n", "2.38", "linux-arm64", "/"),
        )
        for label, extra, max_g, target, sysroot in bad_pregen_cases:
            with self.subTest(case=label):
                out = extra + "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
                res = pl.classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_awslc_app=False,
                    is_proxy_app=False,
                    exit_code=0,
                    combined_output=out,
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                    expected_target=target,
                    max_glibc_str=max_g,
                    aarch64_sysroot=sysroot,
                )
                self.assertEqual(res["status"], "unclassified_failure", (label, res))

        # Unrecognized line on nonzero exit must also fail closed.
        nz_out = "mystery diagnostic line\n" + ARM64_PROXY_AWSLC_FP
        res_nz = pl.classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_awslc_app=True,
            is_proxy_app=True,
            exit_code=1,
            combined_output=nz_out,
            binary_mojang_users_hits=[MOJANG_URL, MOJANG_PATH],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            binary_users_proof=_make_mojang_proof(),
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        self.assertEqual(res_nz["status"], "unclassified_failure", res_nz)

    def test_bare_users_p_in_binary_fails_proof(self) -> None:
        raw_bare = _elf64_stub(183, b"\x00/users/p\x00")
        proof_bare = pl.build_binary_users_proof(raw_bare, strings_text="/users/p\n")
        self.assertFalse(proof_bare["definitive_mojang_only"])
        self.assertEqual(proof_bare["raw_users_unexpected_count"], 1)

        res = pl.classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_awslc_app=True,
            is_proxy_app=True,
            exit_code=1,
            combined_output=ARM64_PROXY_AWSLC_FP,
            binary_mojang_users_hits=[MOJANG_PATH],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            binary_users_proof=proof_bare,
            expected_target="linux-arm64",
            max_glibc_str="2.38",
            aarch64_sysroot="/",
        )
        self.assertEqual(res["status"], "unclassified_failure", res)


class TestReleaseCheckCandidateCLI(unittest.TestCase):
    def _build_fixture(
        self,
        tmp: Path,
        *,
        arch: str = "linux-arm64",
        faults: Optional[dict[str, Any]] = None,
        clean_proxy_rc0: bool = False,
    ) -> tuple[Path, Path, Path, Path]:
        faults = faults or {}
        machine = 183 if arch == "linux-arm64" else 62
        bundle_suffix = "linux-arm64" if arch == "linux-arm64" else "linux-x86_64"
        bundle = tmp / f"beichenmc-v1.0.0-alpha.10-{bundle_suffix}"
        reports = tmp / "reports"
        bin_dir = tmp / "fake_bin"
        bundle.mkdir()
        (bundle / "plugins").mkdir()
        (bundle / "docs").mkdir()
        bin_dir.mkdir()

        # Real launcher, docs, and LICENSE matching repo policy.
        shutil.copy2(REPO_ROOT / "deploy" / "release" / "beichenmc-geyser", bundle / "beichenmc-geyser")
        (bundle / "beichenmc-geyser").chmod(0o755)
        (bundle / "docs" / "GEYSER.md").write_text(
            "Geyser Standalone requires Java 21, Python 3, and PyYAML; none are bundled.\n",
            encoding="utf-8",
        )
        (bundle / "LICENSE").write_text("MIT License\n", encoding="utf-8")

        awslc_banner = b"AWS-LC 5.19.0\x00"
        proxy_extra = faults.get(
            "proxy_bytes",
            awslc_banner + (MOJANG_URL + "\x00" + MOJANG_PATH + "\x00").encode("ascii"),
        )
        main_extra = faults.get("main_bytes", awslc_banner + b"main-clean\x00")
        pregen_extra = faults.get("pregen_bytes", b"pregen-clean\x00")
        (bundle / "xbeichen").write_bytes(_elf64_stub(machine, main_extra))
        (bundle / "xbeichen_proxy").write_bytes(_elf64_stub(machine, proxy_extra))
        (bundle / "xb_pregen").write_bytes(_elf64_stub(machine, pregen_extra))
        for app in ("xbeichen", "xbeichen_proxy", "xb_pregen"):
            (bundle / app).chmod(0o755)

        for pname in sorted(repo_archive.PRIORITY_PLUGINS):
            p = bundle / "plugins" / pname
            p.write_bytes(_elf64_stub(machine, b"AWS-LC 5.19.0\x00plugin-clean\x00"))
            p.chmod(0o755)

        # Tool configuration JSON consumed by temp shims.
        cfg_path = tmp / "shim_cfg.json"
        bd_calls_path = tmp / "blood_dev_calls.jsonl"
        if arch == "linux-arm64":
            bd_outputs = {
                "xbeichen": (0, ARM64_XBEICHEN_AWSLC_OK),
                "xbeichen_proxy": (0, ARM64_PROXY_AWSLC_OK) if clean_proxy_rc0 else (1, ARM64_PROXY_AWSLC_FP),
                "xb_pregen": (0, ARM64_PREGEN_026),
            }
        else:
            bd_outputs = {
                "xbeichen": (0, X86_XBEICHEN_AWSLC_OK),
                "xbeichen_proxy": (0, X86_PROXY_AWSLC_OK) if clean_proxy_rc0 else (1, X86_PROXY_AWSLC_FP),
                "xb_pregen": (0, X86_PREGEN_026),
            }
        if "blood_dev_outputs" in faults:
            bd_outputs.update(faults["blood_dev_outputs"])

        cfg: dict[str, Any] = {
            "arch": arch,
            "faults": {k: v for k, v in faults.items() if k not in ("proxy_bytes", "main_bytes", "pregen_bytes", "blood_dev_outputs")},
            "bd_outputs": {k: [rc, text] for k, (rc, text) in bd_outputs.items()},
            "bd_calls_log": str(bd_calls_path),
        }
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")

        shim_common = textwrap.dedent(
            f"""\
            #!/usr/bin/env python3
            import json, os, sys
            CFG = json.load(open({str(cfg_path)!r}, encoding="utf-8"))
            FAULTS = CFG["faults"]
            ARCH = CFG["arch"]
            TARGET = sys.argv[-1]
            NAME = os.path.basename(TARGET)
            """
        )

        # readelf shim supporting -d [-W], -S -W, --version-info.
        _write_exec(
            bin_dir / "readelf",
            shim_common
            + textwrap.dedent(
                """\
                mode = sys.argv[1]
                if mode == "-d":
                    libs = ["libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0"]
                    if FAULTS.get("add_needed_on") == NAME:
                        libs.append(FAULTS["add_needed_lib"])
                    for lib in libs:
                        print(f" 0x0000000000000001 (NEEDED) Shared library: [{lib}]")
                    if FAULTS.get("rpath_on") == NAME:
                        print(" 0x000000000000000f (RPATH) Library rpath: [/opt/custom]")
                    if FAULTS.get("dt_relr_on") == NAME:
                        print(" 0x0000000000000024 (RELR) 0x1000")
                    sys.exit(0)
                if mode == "-S":
                    print("  [ 0] NULL 0000000000000000")
                    print("  [ 1] .text PROGBITS 0000000000001000")
                    if FAULTS.get("sht_relr_on") == NAME:
                        print("  [ 2] .relr.dyn RELR 0000000000002000")
                    sys.exit(0)
                if mode == "--version-info":
                    max_g = "2.38"
                    if FAULTS.get("glibc_high_on") == NAME:
                        max_g = "2.39"
                    print("Version needs section '.gnu.version_r' contains 1 entries:")
                    print("  0x0000: Version: 1  File: libc.so.6  Cnt: 2")
                    print(f"  0x0010:   Name: GLIBC_{max_g}  Flags: none  Version: 2")
                    if FAULTS.get("glibc_relr_ver_on") == NAME:
                        print("  0x0020:   Name: GLIBC_ABI_DT_RELR  Flags: none  Version: 3")
                    if FAULTS.get("openssl_verneed_on") == NAME:
                        print("  0x0030:   Name: OPENSSL_3.0.0  Flags: none  Version: 4")
                    sys.exit(0)
                sys.stderr.write(f"unexpected readelf args: {sys.argv[1:]}\\n")
                sys.exit(2)
                """
            ),
        )

        # ldd shim (strictly system runtime libs only; zero OpenSSL/AWS-LC .so).
        _write_exec(
            bin_dir / "ldd",
            shim_common
            + textwrap.dedent(
                """\
                ma = "aarch64-linux-gnu" if ARCH == "linux-arm64" else "x86_64-linux-gnu"
                loader = "/lib/ld-linux-aarch64.so.1" if ARCH == "linux-arm64" else "/lib64/ld-linux-x86-64.so.2"
                print("\\tlinux-vdso.so.1 (0x00007f00)")
                if FAULTS.get("relative_ldd_on") == NAME:
                    print("\\tlibhelper.so.1 => ./libhelper.so.1 (0x00007f06)")
                if FAULTS.get("missing_ldd_on") == NAME:
                    print("\\tlibpthread.so.0 => not found")
                else:
                    print(f"\\tlibpthread.so.0 => /lib/{ma}/libpthread.so.0 (0x00007f02)")
                print(f"\\tlibdl.so.2 => /lib/{ma}/libdl.so.2 (0x00007f03)")
                print(f"\\tlibm.so.6 => /lib/{ma}/libm.so.6 (0x00007f04)")
                print(f"\\tlibc.so.6 => /lib/{ma}/libc.so.6 (0x00007f01)")
                print(f"\\t{loader} (0x00007f05)")
                if FAULTS.get("ldd_stderr_on") == NAME:
                    sys.stderr.write("ldd warning: version drift\\n")
                sys.exit(0)
                """
            ),
        )

        # nm shim (satisfies inspect_elf_artifact and real tools/plugin_guard.sh).
        _write_exec(
            bin_dir / "nm",
            shim_common
            + textwrap.dedent(
                """\
                args = sys.argv[1:]
                if NAME == "xbeichen" and "-D" in args and "--defined-only" in args:
                    print("0000000000001000 T blood_rt_alloc")
                    sys.exit(0)
                if NAME.endswith(".so"):
                    if "--defined-only" in args:
                        if FAULTS.get("missing_plugin_entry_on") == NAME:
                            print("0000000000001000 T helper_only")
                        else:
                            print("0000000000001000 T xb_plugin_on_event")
                        sys.exit(0)
                    if "--undefined-only" in args:
                        print("                 U blood_rt_alloc")
                        sys.exit(0)
                if FAULTS.get("unprefixed_ossl_syms_on") == NAME:
                    print("0000000000001000 T SSL_CTX_new")
                    print("0000000000001010 T EVP_DigestInit_ex")
                    sys.exit(0)
                if FAULTS.get("awslc_syms_only_on") == NAME:
                    print("0000000000001000 T anomaly_awslc_SSL_CTX_new")
                    print("0000000000001010 T anomaly_awslc_EVP_DigestInit_ex")
                    sys.exit(0)
                print("0000000000001000 T main")
                sys.exit(0)
                """
            ),
        )

        # strings shim (returns ASCII runs from the synthetic ELF payload).
        _write_exec(
            bin_dir / "strings",
            textwrap.dedent(
                """\
                #!/usr/bin/env python3
                import re, sys
                data = open(sys.argv[-1], "rb").read()
                for m in re.finditer(rb"[\\x20-\\x7e]{4,}", data):
                    print(m.group(0).decode("ascii"))
                """
            ),
        )

        # blood-dev shim recording every invocation to blood_dev_calls.jsonl.
        _write_exec(
            bin_dir / "blood-dev",
            shim_common
            + textwrap.dedent(
                """\
                with open(CFG["bd_calls_log"], "a", encoding="utf-8") as fh:
                    fh.write(json.dumps(sys.argv[1:]) + "\\n")
                rc, text = CFG["bd_outputs"][NAME]
                sys.stdout.write(text)
                sys.exit(int(rc))
                """
            ),
        )

        return bundle, reports, bin_dir, bd_calls_path

    def _run_release_check(
        self,
        args: list[str],
        *,
        prepend_path: Optional[Path] = None,
        exact_path: Optional[str] = None,
    ) -> subprocess.CompletedProcess[str]:
        env = dict(os.environ)
        env["LC_ALL"] = "C"
        env["LANG"] = "C"
        if exact_path is not None:
            env["PATH"] = exact_path
        elif prepend_path is not None:
            env["PATH"] = f"{prepend_path}:{env.get('PATH', '')}"
        return subprocess.run(
            ["bash", str(RELEASE_CHECK_SH), *args],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_usage_retired_flags_and_missing_blood_dev(self) -> None:
        r_help = self._run_release_check(["--help"])
        self.assertEqual(r_help.returncode, 0, r_help.stdout + r_help.stderr)
        self.assertIn("awslc (default)", r_help.stdout)

        r_lab_help = subprocess.run(
            ["bash", str(RUN_PORTABLE_LAB_SH), "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(r_lab_help.returncode, 0, r_lab_help.stdout + r_lab_help.stderr)
        for bad_lab in (
            ["--mode", "check", "--out", "/tmp/x", "--bundle", "/tmp/b", "--profile", "shared-openssl3"],
            ["--mode", "check", "--out", "/tmp/x", "--bundle", "/tmp/b", "--openssl-prefix", "/tmp"],
        ):
            with self.subTest(run_portable_lab=bad_lab):
                rl = subprocess.run(
                    ["bash", str(RUN_PORTABLE_LAB_SH), *bad_lab],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(rl.returncode, 2, rl.stdout + rl.stderr)

        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bundle, reports, bin_dir, _ = self._build_fixture(tmp)

            bad_invocations = (
                [],
                [str(bundle)],
                [str(bundle), str(reports), "extra"],
                ["--unknown", str(bundle), str(reports)],
                ["--profile", "bogus", str(bundle), str(reports)],
                ["--profile", "shared-openssl3", str(bundle), str(reports)],
                ["--openssl-prefix", str(tmp), str(bundle), str(reports)],
                [f"--openssl-prefix={tmp}", str(bundle), str(reports)],
                ["--plugin-set", "bogus", str(bundle), str(reports)],
                ["--target", "bogus", str(bundle), str(reports)],
                ["--target", "linux-x86_64-baseline", "--aarch64-sysroot", "/", str(bundle), str(reports)],
                ["--target", "linux-arm64", "--aarch64-sysroot", "rel/path", str(bundle), str(reports)],
                ["--target", "linux-arm64", "--max-glibc", "bad", str(bundle), str(reports)],
            )
            for argv in bad_invocations:
                with self.subTest(argv=argv):
                    r = self._run_release_check(argv, prepend_path=bin_dir)
                    self.assertEqual(r.returncode, 2, (argv, r.stdout, r.stderr))

            # Unknown bundle basename without --target -> exit 2.
            unknown = tmp / "beichenmc-v1.0.0-unknown"
            unknown.mkdir()
            r_unk = self._run_release_check([str(unknown), str(reports)], prepend_path=bin_dir)
            self.assertEqual(r_unk.returncode, 2)

            # Missing blood-dev must fail closed (exit 1), never skip.
            r_nobd = self._run_release_check(
                ["--blood-dev", str(tmp / "nonexistent-blood-dev"), str(bundle), str(reports)],
                prepend_path=bin_dir,
            )
            self.assertEqual(r_nobd.returncode, 1, r_nobd.stdout + r_nobd.stderr)

    def test_end_to_end_arm64_and_x86_64_awslc_and_strict_profiles(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bundle, reports, bin_dir, bd_calls = self._build_fixture(tmp, arch="linux-arm64")

            # Default profile is awslc: passes (0) with proxy Mojang FP only while preserving raw rc=1 & strict HOLD.
            r_pass = self._run_release_check([str(bundle), str(reports)], prepend_path=bin_dir)
            self.assertEqual(r_pass.returncode, 0, r_pass.stdout + r_pass.stderr)

            report_json = json.loads((reports / "report.json").read_text(encoding="utf-8"))
            self.assertEqual(report_json["schema"], "beichenmc.portable-lab.v2")
            self.assertEqual(report_json["arch"], "linux-arm64")
            self.assertEqual(report_json["aarch64_sysroot"], "/")
            self.assertEqual(report_json["plugin_set"], "priority")
            self.assertEqual(report_json["plugin_count"], 14)
            self.assertEqual(report_json["requested_profile"], "awslc")
            self.assertNotIn("shared-openssl3", report_json["profiles"])
            self.assertNotIn("openssl3_probe", report_json)
            self.assertEqual(report_json["profiles"]["awslc"]["verdict"], "PASS")
            self.assertFalse(report_json["profiles"]["awslc"]["raw_blood_dev_all_zero"])
            self.assertFalse(report_json["profiles"]["awslc"]["dynamic_openssl_present"])
            self.assertTrue(report_json["profiles"]["awslc"]["awslc_static_evidence_all_ok"])
            self.assertEqual(report_json["profiles"]["strict"]["verdict"], "HOLD")

            for app in ("xbeichen", "xbeichen_proxy", "xb_pregen"):
                for suffix in ("stdout", "stderr", "log"):
                    self.assertTrue((reports / "blood-dev" / f"{app}.{suffix}").is_file())
                top_log = reports / f"{app}.log"
                self.assertTrue(top_log.is_file() and not top_log.is_symlink())
            self.assertIn(": /users/p", (reports / "xbeichen_proxy.log").read_text(encoding="utf-8"))

            # blood-dev MUST have run with --strict on all 3 executables with --aarch64-sysroot / and NEVER on plugins/*.so.
            calls = [json.loads(line) for line in bd_calls.read_text(encoding="utf-8").splitlines()]
            self.assertEqual(len(calls), 3, calls)
            checked = {Path(c[-1]).name for c in calls}
            self.assertEqual(checked, {"xbeichen", "xbeichen_proxy", "xb_pregen"})
            for c in calls:
                self.assertIn("release-check", c)
                self.assertIn("--strict", c)
                self.assertIn("--aarch64-sysroot", c)
                self.assertEqual(c[c.index("--aarch64-sysroot") + 1], "/")
                self.assertNotIn("/plugins/", c[-1])

            # strict and both profiles return HOLD (10) on proxy Mojang FP only.
            for prof in ("strict", "both"):
                with self.subTest(profile=prof):
                    rep_p = tmp / f"reports_{prof}"
                    r_hold = self._run_release_check(
                        ["--profile", prof, str(bundle), str(rep_p)],
                        prepend_path=bin_dir,
                    )
                    self.assertEqual(r_hold.returncode, 10, r_hold.stdout + r_hold.stderr)

        # Clean x86_64-baseline bundle with all raw rc=0 passes awslc, strict, and both with exit 0.
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bundle, reports, bin_dir, bd_calls = self._build_fixture(
                tmp, arch="linux-x86_64", clean_proxy_rc0=True
            )
            for prof in ("awslc", "strict", "both"):
                with self.subTest(x86_clean_profile=prof):
                    rep_p = tmp / f"rep_{prof}"
                    r_x86 = self._run_release_check(
                        ["--target", "linux-x86_64-baseline", "--profile", prof, str(bundle), str(rep_p)],
                        prepend_path=bin_dir,
                    )
                    self.assertEqual(r_x86.returncode, 0, r_x86.stdout + r_x86.stderr)
            calls = [json.loads(line) for line in bd_calls.read_text(encoding="utf-8").splitlines()]
            self.assertEqual(len(calls), 9)
            for c in calls:
                self.assertIn("--strict", c)
                self.assertNotIn("--aarch64-sysroot", c)
                self.assertIn("linux-x86_64-baseline", c)

        # Stripped-style symbol-only AWS-LC evidence (no banner) also passes.
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            bundle, reports, bin_dir, _ = self._build_fixture(
                tmp,
                arch="linux-arm64",
                clean_proxy_rc0=True,
                faults={
                    "main_bytes": b"main-clean\x00",
                    "awslc_syms_only_on": "xbeichen",
                },
            )
            r_sym = self._run_release_check(
                ["--profile", "strict", str(bundle), str(reports)],
                prepend_path=bin_dir,
            )
            self.assertEqual(r_sym.returncode, 0, r_sym.stdout + r_sym.stderr)

    def test_end_to_end_negative_matrix_fails_awslc_and_strict(self) -> None:
        sample_plugin = sorted(repo_archive.PRIORITY_PLUGINS)[0]
        cases: tuple[tuple[str, dict[str, Any]], ...] = (
            ("bare_users_p_in_proxy", {"proxy_bytes": b"AWS-LC 5.19.0\x00/users/p\x00"}),
            ("real_home_leak_in_proxy", {"proxy_bytes": b"AWS-LC 5.19.0\x00" + (MOJANG_PATH + "\x00" + SYNTH_HOME + "\x00").encode("ascii")}),
            ("awslc_runner_home_leak_bytes", {"main_bytes": b"AWS-LC 5.19.0\x00" + SYNTH_AWSLC_RUNNER_HOME.encode("ascii") + b"\x00"}),
            ("mac_users_plus_mojang", {"proxy_bytes": b"AWS-LC 5.19.0\x00" + (MOJANG_PATH + "\x00" + SYNTH_MAC + "\x00").encode("ascii")}),
            ("utf16_users_in_proxy", {"proxy_bytes": b"AWS-LC 5.19.0\x00" + (MOJANG_PATH + "\x00").encode("ascii") + "/users/p".encode("utf-16-le") + b"\x00"}),
            ("dynamic_libssl3_on_xbeichen", {"add_needed_on": "xbeichen", "add_needed_lib": "libssl.so.3"}),
            ("dynamic_libcrypto3_on_proxy", {"add_needed_on": "xbeichen_proxy", "add_needed_lib": "libcrypto.so.3"}),
            ("dynamic_awslc_ssl_on_xbeichen", {"add_needed_on": "xbeichen", "add_needed_lib": "libanomaly_awslc_ssl.so"}),
            ("dynamic_awslc_crypto_on_pregen", {"add_needed_on": "xb_pregen", "add_needed_lib": "libanomaly_awslc_crypto.so"}),
            ("openssl_verneed_on_xbeichen", {"openssl_verneed_on": "xbeichen"}),
            ("blood_dev_deps_libssl3", {"blood_dev_outputs": {"xbeichen": (1, ARM64_XBEICHEN_026)}}),
            ("missing_awslc_evidence_on_xbeichen", {"main_bytes": b"stub-no-tls\x00"}),
            ("unprefixed_openssl3_only_on_xbeichen", {"main_bytes": b"OpenSSL 3.0.13 30 Jan 2024\x00", "unprefixed_ossl_syms_on": "xbeichen"}),
            ("mojang_fp_on_non_proxy_xbeichen", {
                "main_bytes": b"AWS-LC 5.19.0\x00" + (MOJANG_URL + "\x00" + MOJANG_PATH + "\x00").encode("ascii"),
                "blood_dev_outputs": {"xbeichen": (1, ARM64_PROXY_AWSLC_FP.replace("xbeichen_proxy", "xbeichen"))},
            }),
            ("dispatched_vex_bmi_warning", {"blood_dev_outputs": {"xbeichen": (0, "WARN  xbeichen [isa] dispatched AVX2/VEX/BMI instructions\nblood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n")}}),
            ("unexpected_dep_on_pregen", {"add_needed_on": "xb_pregen", "add_needed_lib": "libz.so.1"}),
            ("missing_lib_ldd", {"missing_ldd_on": "xbeichen"}),
            ("relative_dependency", {"relative_ldd_on": "xbeichen_proxy"}),
            ("wrong_machine", {"blood_dev_outputs": {
                "xb_pregen": (0, ARM64_PREGEN_026.replace("ELF64 aarch64", "ELF64 x86-64")),
            }}),
            ("ldd_stderr_diagnostic", {"ldd_stderr_on": "xb_pregen"}),
            ("dt_relr_on_xbeichen", {"dt_relr_on": "xbeichen"}),
            ("sht_relr_on_pregen", {"sht_relr_on": "xb_pregen"}),
            ("glibc_relr_ver_on_proxy", {"glibc_relr_ver_on": "xbeichen_proxy"}),
            ("glibc_239_on_xbeichen", {"glibc_high_on": "xbeichen"}),
            ("plugin_openssl_dep", {"add_needed_on": sample_plugin, "add_needed_lib": "libcrypto.so.3"}),
            ("plugin_dynamic_awslc_dep", {"add_needed_on": sample_plugin, "add_needed_lib": "libanomaly_awslc_crypto.so"}),
            ("plugin_unexpected_dep", {"add_needed_on": sample_plugin, "add_needed_lib": "libz.so.1"}),
            ("plugin_dt_relr", {"dt_relr_on": sample_plugin}),
            ("plugin_glibc_239", {"glibc_high_on": sample_plugin}),
            ("plugin_rpath", {"rpath_on": sample_plugin}),
            ("plugin_guard_missing_entry", {"missing_plugin_entry_on": sample_plugin}),
            ("skipped_blood_dev_diag", {"blood_dev_outputs": {"xb_pregen": (0, "SKIP  xb_pregen [cpu] skipped\nblood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n")}}),
            ("unrecognized_blood_dev_diag", {"blood_dev_outputs": {"xb_pregen": (0, "NOTE  xb_pregen [info] unknown\nblood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n")}}),
        )
        for label, faults in cases:
            with self.subTest(negative=label):
                with tempfile.TemporaryDirectory() as td:
                    tmp = Path(td)
                    bundle, reports, bin_dir, _ = self._build_fixture(tmp, faults=faults)
                    r = self._run_release_check(
                        [str(bundle), str(reports)],
                        prepend_path=bin_dir,
                    )
                    self.assertEqual(r.returncode, 1, (label, r.stdout, r.stderr))
                    rep = json.loads((reports / "report.json").read_text(encoding="utf-8"))
                    self.assertEqual(rep["profiles"]["awslc"]["verdict"], "FAIL", label)
                    self.assertEqual(rep["profiles"]["strict"]["verdict"], "FAIL", label)

    def test_self_hygiene_no_private_literals(self) -> None:
        all_forbidden = (
            "".join(["/ho", "me/"]),
            "".join(["/Us", "ers/"]),
            "".join(["/ro", "ot/"]),
            "".join(["/mn", "t/e/"]),
            "".join(["/mn", "t/c/"]),
            "".join(["C:", "\\Us", "ers\\"]),
            "".join([".local/", "state/"]),
            "".join([".blood/", "toolchains"]),
        )
        # portable_lab.py pre-existed with scanner regex/self-test literals for standard OS prefixes.
        portable_lab_forbidden = (
            "".join(["/mn", "t/e/"]),
            "".join(["/mn", "t/c/"]),
            "".join(["C:", "\\Us", "ers\\"]),
            "".join([".local/", "state/"]),
            "".join([".blood/", "toolchains"]),
        )
        checks = (
            (PORTABLE_LAB_DIR / "elf_policy.py", all_forbidden),
            (PORTABLE_LAB_DIR / "run_portable_lab.sh", all_forbidden),
            (PORTABLE_LAB_DIR / "test_portable_lab_026.py", all_forbidden),
            (RELEASE_CHECK_SH, all_forbidden),
            (Path(__file__), all_forbidden),
            (PORTABLE_LAB_DIR / "portable_lab.py", portable_lab_forbidden),
        )
        for path, tokens in checks:
            content = path.read_text(encoding="utf-8")
            for tok in tokens:
                with self.subTest(file=path.name, token=tok):
                    self.assertFalse(tok in content, f"forbidden token {tok!r} in {path}")


if __name__ == "__main__":
    unittest.main()
