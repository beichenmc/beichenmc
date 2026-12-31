#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Independent offline edge-case tests for blood-dev release-check AWS-LC handling.

Runs strictly offline using Python stdlib only (no Blood CLI, no native binaries,
no network, no store/daemon access). All paths and byte buffers are synthetic.
"""

from __future__ import annotations

from pathlib import Path
import sys
import unittest
from typing import Any

# Ensure clean import of portable_lab regardless of caller cwd.
PORTABLE_LAB_DIR = str(Path(__file__).resolve().parent)
if PORTABLE_LAB_DIR not in sys.path:
    sys.path.insert(0, PORTABLE_LAB_DIR)

import portable_lab as pl  # noqa: E402


# Synthetic private-path fragments assembled at runtime so this MIT test file
# contains zero literal home/host paths or private run identifiers.
SYNTH_HOME_PREFIX = "".join(["/ho", "me/"])
SYNTH_MAC_PREFIX = "".join(["/Us", "ers/"])
SYNTH_ROOT_PREFIX = "".join(["/ro", "ot/"])
SYNTH_MNT_E_PREFIX = "".join(["/mn", "t/e/"])
SYNTH_MNT_C_PREFIX = "".join(["/mn", "t/c/"])
SYNTH_WIN_USERS_PREFIX = "".join(["C:", "\\Us", "ers\\"])

SYNTH_HOME_PATH = SYNTH_HOME_PREFIX + "builder/workspace/src/main.c"
SYNTH_MAC_USERS_P = SYNTH_MAC_PREFIX + "pat/work"
SYNTH_TARGET_PROXY = "/opt/release/beichenmc-v1.0.0-linux-x86_64/xbeichen_proxy"
SYNTH_TARGET_MAIN = "/opt/release/beichenmc-v1.0.0-linux-x86_64/xbeichen"
SYNTH_TARGET_PREGEN = "/opt/release/beichenmc-v1.0.0-linux-x86_64/xb_pregen"

MOJANG_URL = "https://api.mojang.com/users/profiles/minecraft"
MOJANG_PATH = "/users/profiles/minecraft/"

OBSERVED_XBEICHEN_LEGACY_OSSL = (
    "FAIL  xbeichen [deps] DT_NEEDED names libcrypto.so.3, "
    "which is not a system library a portable asset may need\n"
    "ok    xbeichen [leak] no private reference in xbeichen's strings\n"
    "ok    xbeichen [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen [leak] docs name no unreleased tooling\n"
    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (5493971 decoded)\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

OBSERVED_PROXY_LEGACY_OSSL = (
    "FAIL  xbeichen_proxy [deps] DT_NEEDED names libssl.so.3, "
    "which is not a system library a portable asset may need\n"
    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
    "ok    xbeichen_proxy [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen_proxy [leak] docs name no unreleased tooling\n"
    "ok    xbeichen_proxy [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
    "blood-dev release-check: FAILED: 2 failing check(s), 0 skipped; do not upload\n"
)

OBSERVED_XBEICHEN_026 = (
    "ok    xbeichen [leak] no private reference in xbeichen's strings\n"
    "ok    xbeichen [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen [leak] docs name no unreleased tooling\n"
    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (5493971 decoded)\n"
    "ok    xbeichen [deps] 4 DT_NEEDED entr(y/ies) are the C runtime, "
    "libm/libdl/libpthread/librt or libgcc_s\n"
    "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped\n"
)

OBSERVED_PROXY_026 = (
    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
    "ok    xbeichen_proxy [leak] no private reference in 0 text doc(s)\n"
    "ok    xbeichen_proxy [leak] docs name no unreleased tooling\n"
    "ok    xbeichen_proxy [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

OBSERVED_PREGEN_026_OK = (
    "ok    xb_pregen [leak] no private reference in xb_pregen's strings\n"
    "ok    xb_pregen [leak] no private reference in 0 text doc(s)\n"
    "ok    xb_pregen [leak] docs name no unreleased tooling\n"
    "ok    xb_pregen [isa] zero AVX/VEX/BMI instructions (123456 decoded)\n"
)

EXACT_026_OK_DEPS_SUFFIX = (
    "DT_NEEDED entr(y/ies) are the C runtime, libm/libdl/libpthread/librt or libgcc_s"
)
EXACT_026_OK_FOOTER = "blood-dev release-check: ok: 1 asset(s), 0 check(s) skipped"

FULL_PREGEN_026_OK = (
    f"{SYNTH_TARGET_PREGEN}  (xb_pregen, linux-x86_64-baseline, binary)\n"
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
    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n"
    "ok    xb_pregen [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xb_pregen [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "\n"
    f"{EXACT_026_OK_FOOTER}\n"
)

FULL_XBEICHEN_026 = (
    f"{SYNTH_TARGET_MAIN}  (xbeichen, linux-x86_64-baseline, binary)\n"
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
    f"ok    xbeichen [deps] 4 {EXACT_026_OK_DEPS_SUFFIX}\n"
    "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "\n"
    f"{EXACT_026_OK_FOOTER}\n"
)

FULL_PROXY_026 = (
    f"{SYNTH_TARGET_PROXY}  (xbeichen_proxy, linux-x86_64-baseline, binary)\n"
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
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu Nehalem\n"
    "ok    xbeichen_proxy [cpu] boots under qemu-x86_64 -cpu qemu64\n"
    "\n"
    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
)

PROOF_REQUIRED_KEYS = (
    "scan_complete",
    "raw_bytes_scanned",
    "raw_users_ci_count",
    "raw_users_mojang_count",
    "raw_users_unexpected_count",
    "raw_users_utf16_count",
    "raw_private_path_count",
    "strings_scanned",
    "strings_users_mojang_count",
    "strings_users_unexpected_count",
    "strings_private_path_count",
    "definitive_mojang_only",
)


def _make_mojang_binary_and_strings(
    mojang_entries: tuple[str, ...] = (MOJANG_URL, MOJANG_PATH),
    extra_bytes: bytes = b"",
    extra_strings: tuple[str, ...] = (),
) -> tuple[bytes, str]:
    parts = [b"\x7fELF\x02\x01\x01\x00", b"benign-banner\x00"]
    for entry in mojang_entries:
        parts.append(entry.encode("ascii"))
        parts.append(b"\x00\x00")
    if extra_bytes:
        parts.append(extra_bytes)
        parts.append(b"\x00")
    raw_bytes = b"".join(parts)
    strings_lines = ["benign-banner", *mojang_entries, *extra_strings]
    return raw_bytes, "\n".join(strings_lines) + "\n"


def _make_valid_proxy_proof() -> dict[str, Any]:
    raw_bytes, strings_text = _make_mojang_binary_and_strings()
    return pl.build_binary_users_proof(
        raw_bytes,
        strings_text=strings_text,
        forbidden_local_paths=(),
    )


def _make_apps(
    *,
    dyn_ossl_needed: list[str],
    awslc_detected: bool,
) -> list[dict[str, Any]]:
    return [
        {
            "name": "xbeichen",
            "kind": "app_awslc",
            "dynamic_openssl_needed": list(dyn_ossl_needed),
            "static_awslc_evidence": {"detected": awslc_detected},
        },
        {
            "name": "xbeichen_proxy",
            "kind": "app_awslc",
            "dynamic_openssl_needed": list(dyn_ossl_needed),
            "static_awslc_evidence": {"detected": awslc_detected},
        },
        {
            "name": "xb_pregen",
            "kind": "app_pure",
            "dynamic_openssl_needed": [],
            "static_awslc_evidence": {"detected": False},
        },
    ]


def _classify_proxy_026(
    combined_output: str = OBSERVED_PROXY_026,
    *,
    exit_code: int = 1,
    proof: dict[str, Any] | None = None,
    use_default_proof: bool = True,
    mojang_hits: list[str] | None = None,
    unexpected_hits: list[str] | None = None,
    private_hits: list[str] | None = None,
    dyn_ossl_needed: list[str] | None = None,
    artifact_name: str = "xbeichen_proxy",
    is_awslc_app: bool = True,
    target_bin_paths: tuple[str, ...] = (SYNTH_TARGET_PROXY,),
) -> dict[str, Any]:
    effective_proof = _make_valid_proxy_proof() if (use_default_proof and proof is None) else proof
    return pl.classify_blood_dev_output(
        artifact_name=artifact_name,
        is_awslc_app=is_awslc_app,
        is_proxy_app=(artifact_name == "xbeichen_proxy"),
        exit_code=exit_code,
        combined_output=combined_output,
        binary_mojang_users_hits=[MOJANG_URL, MOJANG_PATH] if mojang_hits is None else mojang_hits,
        binary_unexpected_users_hits=[] if unexpected_hits is None else unexpected_hits,
        binary_dynamic_openssl_needed=[] if dyn_ossl_needed is None else dyn_ossl_needed,
        target_bin_paths=target_bin_paths,
        binary_private_path_hits=[] if private_hits is None else private_hits,
        binary_users_proof=effective_proof,
    )


def _classify_xbeichen_026(
    combined_output: str = OBSERVED_XBEICHEN_026,
    *,
    exit_code: int = 0,
    dyn_ossl_needed: list[str] | None = None,
    artifact_name: str = "xbeichen",
    is_awslc_app: bool = True,
    mojang_hits: list[str] | None = None,
    unexpected_hits: list[str] | None = None,
    private_hits: list[str] | None = None,
    proof: dict[str, Any] | None = None,
    target_bin_paths: tuple[str, ...] = (SYNTH_TARGET_MAIN,),
) -> dict[str, Any]:
    return pl.classify_blood_dev_output(
        artifact_name=artifact_name,
        is_awslc_app=is_awslc_app,
        is_proxy_app=(artifact_name == "xbeichen_proxy"),
        exit_code=exit_code,
        combined_output=combined_output,
        binary_mojang_users_hits=[] if mojang_hits is None else mojang_hits,
        binary_unexpected_users_hits=[] if unexpected_hits is None else unexpected_hits,
        binary_dynamic_openssl_needed=[] if dyn_ossl_needed is None else dyn_ossl_needed,
        target_bin_paths=target_bin_paths,
        binary_private_path_hits=[] if private_hits is None else private_hits,
        binary_users_proof=proof,
    )


def _classify_pregen_026(
    combined_output: str = FULL_PREGEN_026_OK,
    *,
    exit_code: int = 0,
    dyn_ossl_needed: list[str] | None = None,
    artifact_name: str = "xb_pregen",
    is_awslc_app: bool = False,
    mojang_hits: list[str] | None = None,
    unexpected_hits: list[str] | None = None,
    private_hits: list[str] | None = None,
    proof: dict[str, Any] | None = None,
    target_bin_paths: tuple[str, ...] = (SYNTH_TARGET_PREGEN,),
) -> dict[str, Any]:
    return pl.classify_blood_dev_output(
        artifact_name=artifact_name,
        is_awslc_app=is_awslc_app,
        is_proxy_app=False,
        exit_code=exit_code,
        combined_output=combined_output,
        binary_mojang_users_hits=[] if mojang_hits is None else mojang_hits,
        binary_unexpected_users_hits=[] if unexpected_hits is None else unexpected_hits,
        binary_dynamic_openssl_needed=[] if dyn_ossl_needed is None else dyn_ossl_needed,
        target_bin_paths=target_bin_paths,
        binary_private_path_hits=[] if private_hits is None else private_hits,
        binary_users_proof=proof,
    )


class TestObservedReceipt026Replay(unittest.TestCase):
    def test_observed_026_receipt_replay_all_three_apps(self) -> None:
        # Legacy dynamic OpenSSL receipts MUST now fail closed under AWS-LC policy.
        leg_main = _classify_xbeichen_026(
            OBSERVED_XBEICHEN_LEGACY_OSSL,
            exit_code=1,
            dyn_ossl_needed=["libcrypto.so.3", "libssl.so.3"],
        )
        self.assertEqual(leg_main["status"], "unclassified_failure", leg_main)
        self.assertEqual(len(leg_main["rejected_dynamic_openssl"]), 1)
        self.assertTrue(leg_main["unclassified_failures"])
        leg_proxy = _classify_proxy_026(
            OBSERVED_PROXY_LEGACY_OSSL,
            exit_code=1,
            dyn_ossl_needed=["libcrypto.so.3", "libssl.so.3"],
        )
        self.assertEqual(leg_proxy["status"], "unclassified_failure", leg_proxy)
        self.assertEqual(len(leg_proxy["rejected_dynamic_openssl"]), 1)
        self.assertTrue(leg_proxy["unclassified_failures"])

        r_main = _classify_xbeichen_026()
        r_main["artifact"] = "xbeichen"
        self.assertEqual(r_main["raw_exit_code"], 0)
        self.assertEqual(r_main["status"], "pass", r_main)
        self.assertEqual(r_main["rejected_dynamic_openssl"], [])
        self.assertEqual(len(r_main["classified_mojang_users_fp"]), 0)
        self.assertEqual(len(r_main["classified_ok_records"]), 5)
        self.assertEqual(len(r_main["classified_summary_footers"]), 1)
        self.assertEqual(r_main["unclassified_failures"], [])
        self.assertIn("footer_validation", r_main)

        r_proxy = _classify_proxy_026()
        r_proxy["artifact"] = "xbeichen_proxy"
        self.assertEqual(r_proxy["raw_exit_code"], 1)
        self.assertEqual(r_proxy["status"], "classified_blockers_only", r_proxy)
        self.assertEqual(r_proxy["rejected_dynamic_openssl"], [])
        self.assertEqual(len(r_proxy["classified_mojang_users_fp"]), 1)
        self.assertEqual(len(r_proxy["classified_ok_records"]), 3)
        self.assertEqual(len(r_proxy["classified_summary_footers"]), 1)
        self.assertEqual(r_proxy["unclassified_failures"], [])
        self.assertIn("footer_validation", r_proxy)

        r_pregen = pl.classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_awslc_app=False,
            is_proxy_app=False,
            exit_code=0,
            combined_output=OBSERVED_PREGEN_026_OK,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            target_bin_paths=(SYNTH_TARGET_PREGEN,),
            binary_private_path_hits=[],
            binary_users_proof=None,
        )
        r_pregen["artifact"] = "xb_pregen"
        self.assertEqual(r_pregen["raw_exit_code"], 0)
        self.assertEqual(r_pregen["status"], "pass", r_pregen)
        self.assertEqual(len(r_pregen["classified_ok_records"]), 4)
        self.assertEqual(r_pregen["unclassified_failures"], [])

        # End-to-end evaluate_profiles matrix on clean AWS-LC + proxy Mojang FP only.
        bd_reports = [r_main, r_proxy, r_pregen]
        common_issues = [
            line
            for bd in bd_reports
            for line in bd.get("unclassified_failures", [])
        ]
        self.assertEqual(common_issues, [])
        apps = _make_apps(dyn_ossl_needed=[], awslc_detected=True)

        v_awslc = pl.evaluate_profiles(
            profile="awslc",
            common_issues=common_issues,
            app_reports=apps,
            plugin_reports=[],
            blood_dev_reports=bd_reports,
        )
        self.assertEqual(v_awslc["awslc_verdict"], "PASS")
        self.assertEqual(v_awslc["strict_verdict"], "HOLD")
        self.assertEqual(v_awslc["exit_code"], pl.EXIT_OK)
        self.assertFalse(v_awslc["all_bd_native_zero"])

        v_strict = pl.evaluate_profiles(
            profile="strict",
            common_issues=common_issues,
            app_reports=apps,
            plugin_reports=[],
            blood_dev_reports=bd_reports,
        )
        self.assertEqual(v_strict["awslc_verdict"], "PASS")
        self.assertEqual(v_strict["strict_verdict"], "HOLD")
        self.assertEqual(v_strict["exit_code"], pl.EXIT_STRICT_HOLD)
        self.assertFalse(v_strict["all_bd_native_zero"])

        v_both = pl.evaluate_profiles(
            profile="both",
            common_issues=common_issues,
            app_reports=apps,
            plugin_reports=[],
            blood_dev_reports=bd_reports,
        )
        self.assertEqual(v_both["awslc_verdict"], "PASS")
        self.assertEqual(v_both["strict_verdict"], "HOLD")
        self.assertEqual(v_both["exit_code"], pl.EXIT_STRICT_HOLD)
        self.assertFalse(v_both["all_bd_native_zero"])

    def test_nonzero_raw_exit_never_yields_strict_pass(self) -> None:
        r_proxy = _classify_proxy_026()
        r_proxy["artifact"] = "xbeichen_proxy"
        self.assertEqual(r_proxy["status"], "classified_blockers_only")
        static_apps = _make_apps(dyn_ossl_needed=[], awslc_detected=True)
        for prof, exp_rc in (("awslc", pl.EXIT_OK), ("strict", pl.EXIT_STRICT_HOLD), ("both", pl.EXIT_STRICT_HOLD)):
            with self.subTest(profile=prof):
                res = pl.evaluate_profiles(
                    profile=prof,
                    common_issues=[],
                    app_reports=static_apps,
                    plugin_reports=[],
                    blood_dev_reports=[r_proxy],
                )
                self.assertNotEqual(res["strict_verdict"], "PASS")
                self.assertFalse(res["strict_ok"])
                self.assertFalse(res["all_bd_native_zero"])
                self.assertEqual(res["exit_code"], exp_rc)

        # Even a contradictory dict claiming status="pass" with raw_exit_code=1 must not pass strict or awslc.
        bogus_bd = [{"artifact": "xbeichen_proxy", "raw_exit_code": 1, "status": "pass", "unclassified_failures": []}]
        res_bogus = pl.evaluate_profiles(
            profile="strict",
            common_issues=[],
            app_reports=static_apps,
            plugin_reports=[],
            blood_dev_reports=bogus_bd,
        )
        self.assertNotEqual(res_bogus["strict_verdict"], "PASS")
        self.assertEqual(res_bogus["exit_code"], pl.EXIT_FAIL)
        self.assertFalse(res_bogus["all_bd_native_zero"])

    def test_crlf_line_endings_and_target_path_basename(self) -> None:
        r_main = _classify_xbeichen_026(OBSERVED_XBEICHEN_026.replace("\n", "\r\n"))
        self.assertEqual(r_main["status"], "pass", r_main)
        self.assertEqual(len(r_main["classified_ok_records"]), 5)
        self.assertEqual(len(r_main["classified_summary_footers"]), 1)

        # Target path with synthetic home prefix must not mask a separate leaked path.
        synth_target = SYNTH_HOME_PREFIX + "runner/bundle/xbeichen_proxy"
        leaked = SYNTH_HOME_PREFIX + "builder/other/file.c"
        out = (
            f"FAIL  {synth_target} [leak] a private reference in {synth_target}'s strings: {leaked}\n"
            f"ok    {synth_target} [leak] no private reference in 0 text doc(s)\n"
            f"ok    {synth_target} [leak] docs name no unreleased tooling\n"
            f"ok    {synth_target} [isa] zero AVX/VEX/BMI instructions (694614 decoded)\n"
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
        )
        r_leak = _classify_proxy_026(out, target_bin_paths=(synth_target,))
        self.assertEqual(r_leak["status"], "unclassified_failure", r_leak)
        self.assertTrue(r_leak["unclassified_failures"])

    def test_inputs_are_not_mutated(self) -> None:
        mojang = [MOJANG_URL, MOJANG_PATH]
        unexp: list[str] = []
        priv: list[str] = []
        dyn_ossl: list[str] = []
        proof = _make_valid_proxy_proof()
        proof_copy = dict(proof)
        pl.classify_blood_dev_output(
            artifact_name="xbeichen_proxy",
            is_awslc_app=True,
            is_proxy_app=True,
            exit_code=1,
            combined_output=OBSERVED_PROXY_026,
            binary_mojang_users_hits=mojang,
            binary_unexpected_users_hits=unexp,
            binary_dynamic_openssl_needed=dyn_ossl,
            target_bin_paths=(SYNTH_TARGET_PROXY,),
            binary_private_path_hits=priv,
            binary_users_proof=proof,
        )
        self.assertEqual(mojang, [MOJANG_URL, MOJANG_PATH])
        self.assertEqual(unexp, [])
        self.assertEqual(priv, [])
        self.assertEqual(dyn_ossl, [])
        self.assertEqual(proof, proof_copy)


class TestPositiveRecordsAndSkipRejection(unittest.TestCase):
    def test_isa_decoded_count_bounds(self) -> None:
        # 0 decoded MUST be rejected on both rc=1 and rc=0.
        out_zero = OBSERVED_XBEICHEN_026.replace("(5493971 decoded)", "(0 decoded)")
        r_zero_0x = _classify_xbeichen_026(out_zero, exit_code=0)
        self.assertEqual(r_zero_0x["status"], "unclassified_failure", r_zero_0x)

        out_zero_rc0 = OBSERVED_PREGEN_026_OK.replace("(123456 decoded)", "(0 decoded)")
        r_zero_0 = pl.classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_awslc_app=False,
            is_proxy_app=False,
            exit_code=0,
            combined_output=out_zero_rc0,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
        )
        self.assertEqual(r_zero_0["status"], "unclassified_failure", r_zero_0)
        self.assertTrue(r_zero_0["unclassified_failures"])

        # 1 decoded and 5493971 decoded MUST be accepted.
        for count in (1, 5493971):
            with self.subTest(decoded=count):
                out = OBSERVED_XBEICHEN_026.replace("(5493971 decoded)", f"({count} decoded)")
                res = _classify_xbeichen_026(out)
                self.assertEqual(res["status"], "pass", res)
                self.assertEqual(len(res["classified_ok_records"]), 5)

    def test_text_docs_count_bounds(self) -> None:
        for doc_count in (0, 1, 7):
            with self.subTest(doc_count=doc_count):
                out = OBSERVED_XBEICHEN_026.replace(
                    "in 0 text doc(s)", f"in {doc_count} text doc(s)"
                )
                res = _classify_xbeichen_026(out)
                self.assertEqual(res["status"], "pass", res)

        out_neg = OBSERVED_XBEICHEN_026.replace("in 0 text doc(s)", "in -1 text doc(s)")
        self.assertEqual(_classify_xbeichen_026(out_neg)["status"], "unclassified_failure")

    def test_ok_record_wrong_artifact_rejected(self) -> None:
        bad_lines = (
            "ok    xb_pregen [leak] no private reference in xb_pregen's strings",
            "ok    xbeichen [leak] no private reference in xb_pregen's strings",
            "ok    xb_pregen [leak] no private reference in 0 text doc(s)",
            "ok    xbeichen_proxy [leak] docs name no unreleased tooling",
            "ok    xb_pregen [isa] zero AVX/VEX/BMI instructions (5493971 decoded)",
        )
        for bad in bad_lines:
            with self.subTest(bad=bad):
                out = f"{bad}\n{EXACT_026_OK_FOOTER}\n"
                res = _classify_xbeichen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (bad, res))

    def test_ok_record_novel_or_skip_partial_keywords_rejected(self) -> None:
        bad_ok_lines = (
            "ok    xbeichen [leak] ignored 1 private reference",
            "ok    xbeichen [deps] skipped libcrypto.so.3",
            "ok    xbeichen [isa] partial scan",
            "ok    xbeichen [leak] incomplete scan",
            "ok    xbeichen [leak] truncated strings",
            "ok    xbeichen [leak] unscanned binary",
            "ok    xbeichen [leak] not checked",
            "ok    xbeichen [leak] bypass enabled",
            "ok    xbeichen [leak] warning: minor issue",
            "ok    xbeichen [leak] error ignored",
            "ok    xbeichen [leak] failed check suppressed",
            "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (10 decoded) skipped",
            "ok    xbeichen [leak] docs name no unreleased tooling (partial)",
            "ok    xbeichen [leak] no private reference in 0 text doc(s) (skipped)",
            "ok    xbeichen [leak] no private reference in xbeichen's strings; warning",
            "ok    xbeichen [deps] bypassed check",
            "ok    xbeichen [deps] libz.so.1 not verified",
            "ok    xbeichen [deps] 0 libs scanned",
        )
        for bad in bad_ok_lines:
            with self.subTest(bad=bad, rc=1):
                out = (
                    f"{bad}\n"
                    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
                )
                res = _classify_xbeichen_026(out, exit_code=1)
                self.assertEqual(res["status"], "unclassified_failure", (bad, res))

            with self.subTest(bad=bad, rc=0):
                res0 = pl.classify_blood_dev_output(
                    artifact_name="xbeichen",
                    is_awslc_app=True,
                    is_proxy_app=False,
                    exit_code=0,
                    combined_output=f"{bad}\n",
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                )
                self.assertEqual(res0["status"], "unclassified_failure", (bad, res0))

    def test_skip_warn_error_fail_lines_rejected_on_rc0_and_rc1(self) -> None:
        bad_records = (
            "SKIP  xb_pregen [isa] objdump unavailable",
            "skip  xb_pregen [leak] skipped text docs",
            "WARN  xb_pregen [glibc] could not verify",
            "warn  xb_pregen [deps] unknown entry",
            "WARN  xb_pregen [isa] dispatched AVX2/VEX/BMI instructions",
            "ERROR xb_pregen [isa] decoder error",
            "FAIL  xb_pregen [leak] unexpected finding",
        )
        for bad in bad_records:
            with self.subTest(bad=bad, rc=0):
                res0 = pl.classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_awslc_app=False,
                    is_proxy_app=False,
                    exit_code=0,
                    combined_output=OBSERVED_PREGEN_026_OK + f"{bad}\n",
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                )
                self.assertEqual(res0["status"], "unclassified_failure", (bad, res0))
                self.assertTrue(res0["unclassified_failures"])

            with self.subTest(bad=bad, rc=1):
                out1 = (
                    f"{bad.replace('xb_pregen', 'xbeichen_proxy')}\n"
                    "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
                    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
                )
                res1 = _classify_proxy_026(out1, exit_code=1)
                self.assertEqual(res1["status"], "unclassified_failure", (bad, res1))

    def test_rc0_anomalies_fail_both_profiles(self) -> None:
        cases = (
            (
                "fail_line",
                OBSERVED_PREGEN_026_OK
                + "FAIL  xb_pregen [leak] a private reference in xb_pregen's strings: "
                + SYNTH_HOME_PATH
                + "\n",
            ),
            (
                "skipped_footer_failed",
                OBSERVED_PREGEN_026_OK
                + "blood-dev release-check: FAILED: 0 failing check(s), 1 skipped; do not upload\n",
            ),
            (
                "skipped_footer_pass",
                OBSERVED_PREGEN_026_OK
                + "blood-dev release-check: PASS: 0 failing check(s), 1 skipped\n",
            ),
            (
                "failed_footer",
                OBSERVED_PREGEN_026_OK
                + "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n",
            ),
            (
                "zero_decoded",
                OBSERVED_PREGEN_026_OK.replace("(123456 decoded)", "(0 decoded)"),
            ),
        )
        apps = _make_apps(dyn_ossl_needed=[], awslc_detected=True)
        for label, out in cases:
            with self.subTest(case=label):
                bd = pl.classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_awslc_app=False,
                    is_proxy_app=False,
                    exit_code=0,
                    combined_output=out,
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                )
                self.assertEqual(bd["status"], "unclassified_failure", (label, bd))
                self.assertTrue(bd["unclassified_failures"], (label, bd))

                # Even with empty common_issues, evaluate_profiles MUST fail both profiles!
                for prof in ("awslc", "strict", "both"):
                    verdict = pl.evaluate_profiles(
                        profile=prof,
                        common_issues=[],
                        app_reports=apps,
                        plugin_reports=[],
                        blood_dev_reports=[bd],
                    )
                    self.assertEqual(verdict["awslc_verdict"], "FAIL", (label, prof, verdict))
                    self.assertEqual(verdict["strict_verdict"], "FAIL", (label, prof, verdict))
                    self.assertEqual(verdict["exit_code"], pl.EXIT_FAIL, (label, prof, verdict))


class TestFooterValidationAndDiscrepancies(unittest.TestCase):
    def test_exact_counts_accepted(self) -> None:
        self.assertEqual(_classify_xbeichen_026()["status"], "pass")
        self.assertEqual(_classify_proxy_026()["status"], "classified_blockers_only")

    def test_count_mismatches_rejected(self) -> None:
        # Higher than classified: 2 vs 1 on xbeichen_proxy.
        out_2v1 = OBSERVED_PROXY_026.replace("1 failing check(s)", "2 failing check(s)")
        self.assertEqual(_classify_proxy_026(out_2v1)["status"], "unclassified_failure")

        # Lower than classified: 0 vs 1 on xbeichen_proxy.
        out_0 = OBSERVED_PROXY_026.replace("1 failing check(s)", "0 failing check(s)")
        self.assertEqual(_classify_proxy_026(out_0)["status"], "unclassified_failure")

    def test_nonzero_skipped_rejected(self) -> None:
        out_skip_1 = OBSERVED_PROXY_026.replace("0 skipped", "1 skipped")
        self.assertEqual(_classify_proxy_026(out_skip_1)["status"], "unclassified_failure")

        out_pass_skip = (
            OBSERVED_PREGEN_026_OK
            + "blood-dev release-check: ok: 0 failing check(s), 1 skipped\n"
        )
        res = pl.classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_awslc_app=False,
            is_proxy_app=False,
            exit_code=0,
            combined_output=out_pass_skip,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
        )
        self.assertEqual(res["status"], "unclassified_failure", res)

    def test_missing_026_footer_when_structured_lines_present_rejected(self) -> None:
        no_footer_proxy = "\n".join(OBSERVED_PROXY_026.splitlines()[:-1]) + "\n"
        self.assertEqual(_classify_proxy_026(no_footer_proxy)["status"], "unclassified_failure")

        fail_only_no_footer = (
            "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p\n"
        )
        self.assertEqual(_classify_proxy_026(fail_only_no_footer)["status"], "unclassified_failure")

    def test_duplicate_and_conflicting_footers_rejected(self) -> None:
        dup_same = (
            OBSERVED_PROXY_026
            + "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
        )
        self.assertEqual(_classify_proxy_026(dup_same)["status"], "unclassified_failure")

        dup_conflict = (
            OBSERVED_PROXY_026
            + "blood-dev release-check: FAILED: 2 failing check(s), 0 skipped; do not upload\n"
        )
        self.assertEqual(_classify_proxy_026(dup_conflict)["status"], "unclassified_failure")

        mixed_026_legacy = OBSERVED_PROXY_026 + "release-check: failed (1 error)\n"
        self.assertEqual(_classify_proxy_026(mixed_026_legacy)["status"], "unclassified_failure")

        dup_legacy = (
            "FAIL: private path pattern matched: /users/profiles/minecraft/\n"
            "release-check: failed (1 error)\n"
            "release-check: failed (1 error)\n"
        )
        self.assertEqual(_classify_proxy_026(dup_legacy)["status"], "unclassified_failure")

    def test_footer_with_extra_or_novel_text_rejected(self) -> None:
        bad_footers = (
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; glibc exceeded; do not upload",
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload (extra warning)",
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload; libz.so.1",
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload; partial ISA",
        )
        base = "\n".join(OBSERVED_PROXY_026.splitlines()[:-1]) + "\n"
        for footer in bad_footers:
            with self.subTest(footer=footer):
                res = _classify_proxy_026(base + footer + "\n")
                self.assertEqual(res["status"], "unclassified_failure", (footer, res))

        bad_pass_footers = (
            "blood-dev release-check: ok (1 issue)",
            "blood-dev release-check: ok (1 blocker)",
            "blood-dev release-check: ok (0 errors, 2 findings)",
            "blood-dev release-check: PASS: 0 failing check(s), 0 skipped; do not upload",
            "blood-dev release-check: PASS: 0 failing check(s), 0 skipped; 1 unverified",
        )
        for footer in bad_pass_footers:
            with self.subTest(pass_footer=footer):
                res_pf = pl.classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_awslc_app=False,
                    is_proxy_app=False,
                    exit_code=0,
                    combined_output=OBSERVED_PREGEN_026_OK + footer + "\n",
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                )
                self.assertEqual(res_pf["status"], "unclassified_failure", (footer, res_pf))

        good_pass_footers = (
            "blood-dev release-check: ok (0 failing check(s), 0 skipped)",
            "blood-dev release-check: PASS: 0 failing check(s), 0 skipped",
        )
        for footer in good_pass_footers:
            with self.subTest(good_pass_footer=footer):
                res_ok = pl.classify_blood_dev_output(
                    artifact_name="xb_pregen",
                    is_awslc_app=False,
                    is_proxy_app=False,
                    exit_code=0,
                    combined_output=OBSERVED_PREGEN_026_OK + footer + "\n",
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                )
                self.assertEqual(res_ok["status"], "pass", (footer, res_ok))

    def test_legacy_footer_count_cross_validation(self) -> None:
        ok_1 = (
            "FAIL: private path pattern matched: /users/profiles/minecraft/\n"
            "release-check: failed (1 error)\n"
        )
        self.assertEqual(_classify_proxy_026(ok_1)["status"], "classified_blockers_only")

        mismatch_high = (
            "FAIL: private path pattern matched: /users/profiles/minecraft/\n"
            "release-check: failed (2 errors)\n"
        )
        self.assertEqual(_classify_proxy_026(mismatch_high)["status"], "unclassified_failure")

        mismatch_zero = (
            "FAIL: private path pattern matched: /users/profiles/minecraft/\n"
            "release-check: failed (0 errors)\n"
        )
        self.assertEqual(_classify_proxy_026(mismatch_zero)["status"], "unclassified_failure")

        # Dynamic OpenSSL is ALWAYS rejected even with matching legacy footer.
        dyn_1 = (
            "FAIL: dynamic library not portable: libssl.so.3\n"
            "release-check: failed (1 error)\n"
        )
        self.assertEqual(_classify_xbeichen_026(dyn_1, exit_code=1)["status"], "unclassified_failure")


class TestUsersPartialMarkerAndBinaryProof(unittest.TestCase):
    def test_valid_mojang_only_binary_proof_allows_partial_marker(self) -> None:
        raw_bytes, strings_text = _make_mojang_binary_and_strings()
        proof = pl.build_binary_users_proof(
            raw_bytes,
            strings_text=strings_text,
            forbidden_local_paths=(),
        )
        for key in PROOF_REQUIRED_KEYS:
            self.assertIn(key, proof)
        self.assertIs(proof["scan_complete"], True)
        self.assertEqual(proof["raw_bytes_scanned"], len(raw_bytes))
        self.assertIs(proof["strings_scanned"], True)
        self.assertEqual(proof["raw_users_ci_count"], 2)
        self.assertEqual(proof["raw_users_mojang_count"], 2)
        self.assertEqual(proof["raw_users_unexpected_count"], 0)
        self.assertEqual(proof["raw_users_utf16_count"], 0)
        self.assertEqual(proof["raw_private_path_count"], 0)
        self.assertEqual(proof["strings_users_mojang_count"], 2)
        self.assertEqual(proof["strings_users_unexpected_count"], 0)
        self.assertEqual(proof["strings_private_path_count"], 0)
        self.assertIs(proof["definitive_mojang_only"], True)

        res = _classify_proxy_026(proof=proof)
        self.assertEqual(res["status"], "classified_blockers_only", res)
        self.assertEqual(len(res["classified_mojang_users_fp"]), 1)

    def test_partial_marker_without_proof_rejected(self) -> None:
        res = _classify_proxy_026(proof=None, use_default_proof=False)
        self.assertEqual(res["status"], "unclassified_failure", res)
        self.assertEqual(res["classified_mojang_users_fp"], [])

    def test_partial_marker_with_incomplete_or_tampered_proof_rejected(self) -> None:
        base = _make_valid_proxy_proof()
        mutations: dict[str, dict[str, Any]] = {
            "scan_complete_false": {"scan_complete": False},
            "scan_complete_int": {"scan_complete": 1},
            "raw_bytes_zero": {"raw_bytes_scanned": 0},
            "raw_bytes_bool": {"raw_bytes_scanned": True},
            "strings_scanned_false": {"strings_scanned": False},
            "raw_users_ci_zero": {"raw_users_ci_count": 0, "raw_users_mojang_count": 0},
            "raw_mojang_lt_ci": {"raw_users_mojang_count": 1},
            "raw_mojang_gt_ci": {"raw_users_mojang_count": 3},
            "raw_unexpected_1": {"raw_users_unexpected_count": 1},
            "raw_unexpected_neg": {"raw_users_unexpected_count": -1},
            "raw_private_1": {"raw_private_path_count": 1},
            "raw_utf16_1": {"raw_users_utf16_count": 1},
            "strings_mojang_zero": {"strings_users_mojang_count": 0},
            "strings_unexpected_1": {"strings_users_unexpected_count": 1},
            "strings_private_1": {"strings_private_path_count": 1},
            "definitive_false": {"definitive_mojang_only": False},
            "definitive_int": {"definitive_mojang_only": 1},
        }
        for label, patch in mutations.items():
            tampered = dict(base)
            # Keep definitive_mojang_only forged True except in explicit definitive_false/int tests.
            tampered["definitive_mojang_only"] = True
            tampered.update(patch)
            with self.subTest(mutation=label):
                res = _classify_proxy_026(proof=tampered)
                self.assertEqual(res["status"], "unclassified_failure", (label, tampered, res))
                self.assertEqual(res["classified_mojang_users_fp"], [])

        # Missing any required key must also fail closed.
        for key in PROOF_REQUIRED_KEYS:
            missing = dict(base)
            del missing[key]
            with self.subTest(missing_key=key):
                res = _classify_proxy_026(proof=missing)
                self.assertEqual(res["status"], "unclassified_failure", (key, res))

    def test_partial_marker_corroboration_checks(self) -> None:
        # Empty binary_mojang_users_hits even with valid proof -> REJECT.
        self.assertEqual(_classify_proxy_026(mojang_hits=[])["status"], "unclassified_failure")
        # Non-Mojang entry smuggled into binary_mojang_users_hits -> REJECT.
        self.assertEqual(
            _classify_proxy_026(mojang_hits=[MOJANG_PATH, "/users/bob/"])["status"],
            "unclassified_failure",
        )
        # Non-empty binary_unexpected_users_hits -> REJECT.
        self.assertEqual(
            _classify_proxy_026(unexpected_hits=["/users/private/secret"])["status"],
            "unclassified_failure",
        )
        # Non-empty binary_private_path_hits -> REJECT.
        self.assertEqual(
            _classify_proxy_026(private_hits=[f"[{SYNTH_HOME_PREFIX}] {SYNTH_HOME_PATH}"])["status"],
            "unclassified_failure",
        )

    def test_binary_with_mojang_plus_private_or_upper_users_rejected(self) -> None:
        cases = (
            ("lowercase_users_private", "/users/private/secret", ("/users/private/secret",)),
            ("uppercase_Users_p", SYNTH_MAC_USERS_P, (SYNTH_MAC_USERS_P,)),
            ("home_private_path", SYNTH_HOME_PATH, (SYNTH_HOME_PATH,)),
            ("root_private_path", SYNTH_ROOT_PREFIX + "secret/key", (SYNTH_ROOT_PREFIX + "secret/key",)),
            ("traversal_mojang", MOJANG_PATH + "../../etc/passwd", (MOJANG_PATH + "../../etc/passwd",)),
            ("mixed_case_mojang", "/uSeRs/profiles/minecraft/", ("/uSeRs/profiles/minecraft/",)),
        )
        for label, payload, extra_str in cases:
            with self.subTest(case=label):
                raw_bytes, strings_text = _make_mojang_binary_and_strings(
                    extra_bytes=payload.encode("ascii"),
                    extra_strings=extra_str,
                )
                proof = pl.build_binary_users_proof(
                    raw_bytes,
                    strings_text=strings_text,
                    forbidden_local_paths=(),
                )
                self.assertIs(proof["definitive_mojang_only"], False, (label, proof))
                res = _classify_proxy_026(proof=proof)
                self.assertEqual(res["status"], "unclassified_failure", (label, proof, res))

    def test_binary_with_utf16_users_patterns_rejected(self) -> None:
        utf16_cases = (
            ("utf16le_lower_users_p", "/users/p".encode("utf-16-le")),
            ("utf16le_upper_Users_p", (SYNTH_MAC_PREFIX + "p").encode("utf-16-le")),
            ("utf16be_lower_users_p", "/users/p".encode("utf-16-be")),
            ("utf16be_upper_Users_p", (SYNTH_MAC_PREFIX + "p").encode("utf-16-be")),
            ("utf16le_home_prefix", (SYNTH_HOME_PREFIX + "builder/x").encode("utf-16-le")),
        )
        for label, encoded in utf16_cases:
            with self.subTest(case=label):
                raw_bytes, strings_text = _make_mojang_binary_and_strings(extra_bytes=encoded)
                proof = pl.build_binary_users_proof(
                    raw_bytes,
                    strings_text=strings_text,
                    forbidden_local_paths=(),
                )
                if "users" in label.lower():
                    self.assertGreaterEqual(proof["raw_users_utf16_count"], 1, (label, proof))
                else:
                    self.assertGreaterEqual(proof["raw_private_path_count"], 1, (label, proof))
                self.assertIs(proof["definitive_mojang_only"], False, (label, proof))
                res = _classify_proxy_026(proof=proof)
                self.assertEqual(res["status"], "unclassified_failure", (label, proof, res))

        # Lowercase Windows users path must also fail proof.
        win_lower = "".join(["c:", "\\us", "ers\\pat\\proj"])
        raw_win, str_win = _make_mojang_binary_and_strings(
            extra_bytes=win_lower.encode("ascii"),
            extra_strings=(win_lower,),
        )
        proof_win = pl.build_binary_users_proof(raw_win, strings_text=str_win)
        self.assertIs(proof_win["definitive_mojang_only"], False, proof_win)
        self.assertEqual(_classify_proxy_026(proof=proof_win)["status"], "unclassified_failure")

    def test_binary_no_cap_blindspot_after_many_mojang_hits(self) -> None:
        # 15 valid Mojang strings followed by 1 late /users/private/late string.
        many_mojang = tuple(f"{MOJANG_PATH}player{i}" for i in range(15))
        late_users = "/users/private/late"
        raw_bytes, strings_text = _make_mojang_binary_and_strings(
            mojang_entries=many_mojang,
            extra_bytes=late_users.encode("ascii"),
            extra_strings=(late_users,),
        )
        proof = pl.build_binary_users_proof(
            raw_bytes,
            strings_text=strings_text,
            forbidden_local_paths=(),
        )
        self.assertEqual(proof["raw_users_mojang_count"], 15)
        self.assertGreaterEqual(proof["raw_users_unexpected_count"], 1)
        self.assertGreaterEqual(proof["strings_users_unexpected_count"], 1)
        self.assertIs(proof["definitive_mojang_only"], False)
        self.assertEqual(_classify_proxy_026(proof=proof)["status"], "unclassified_failure")

        # 15 valid Mojang strings followed by 1 late synthetic home path.
        raw_h, str_h = _make_mojang_binary_and_strings(
            mojang_entries=many_mojang,
            extra_bytes=SYNTH_HOME_PATH.encode("ascii"),
            extra_strings=(SYNTH_HOME_PATH,),
        )
        proof_h = pl.build_binary_users_proof(raw_h, strings_text=str_h, forbidden_local_paths=())
        self.assertGreaterEqual(proof_h["raw_private_path_count"], 1)
        self.assertGreaterEqual(proof_h["strings_private_path_count"], 1)
        self.assertIs(proof_h["definitive_mojang_only"], False)
        self.assertEqual(_classify_proxy_026(proof=proof_h)["status"], "unclassified_failure")

        # Pure 15 valid Mojang strings with nothing bad MUST succeed.
        raw_ok, str_ok = _make_mojang_binary_and_strings(mojang_entries=many_mojang)
        proof_ok = pl.build_binary_users_proof(raw_ok, strings_text=str_ok, forbidden_local_paths=())
        self.assertEqual(proof_ok["raw_users_ci_count"], 15)
        self.assertEqual(proof_ok["raw_users_mojang_count"], 15)
        self.assertEqual(proof_ok["strings_users_mojang_count"], 15)
        self.assertIs(proof_ok["definitive_mojang_only"], True)
        self.assertEqual(_classify_proxy_026(proof=proof_ok)["status"], "classified_blockers_only")

    def test_binary_raw_bytes_and_strings_discrepancy_and_empty_bytes(self) -> None:
        # Empty binary bytes must fail proof.
        empty_proof = pl.build_binary_users_proof(b"", strings_text="", forbidden_local_paths=())
        self.assertEqual(empty_proof["raw_bytes_scanned"], 0)
        self.assertIs(empty_proof["definitive_mojang_only"], False)

        # Hidden /users/private/hidden present in raw_bytes even if omitted from strings_text.
        raw_hidden, str_clean = _make_mojang_binary_and_strings(
            extra_bytes=b"/users/private/hidden",
            extra_strings=(),
        )
        proof_hidden = pl.build_binary_users_proof(raw_hidden, strings_text=str_clean)
        self.assertGreaterEqual(proof_hidden["raw_users_unexpected_count"], 1)
        self.assertIs(proof_hidden["definitive_mojang_only"], False)

        # Forbidden local path present in raw_bytes only.
        raw_forb, str_forb = _make_mojang_binary_and_strings(
            extra_bytes=b"/opt/private-build-root/src",
            extra_strings=(),
        )
        proof_forb = pl.build_binary_users_proof(
            raw_forb,
            strings_text=str_forb,
            forbidden_local_paths=("/opt/private-build-root",),
        )
        self.assertGreaterEqual(proof_forb["raw_private_path_count"], 1)
        self.assertIs(proof_forb["definitive_mojang_only"], False)

        # Unexpected /users/ in strings_text even if omitted from raw_bytes.
        raw_clean, str_bad = _make_mojang_binary_and_strings(
            extra_strings=("/users/unexpected/only-in-strings",),
        )
        proof_str_bad = pl.build_binary_users_proof(raw_clean, strings_text=str_bad)
        self.assertGreaterEqual(proof_str_bad["strings_users_unexpected_count"], 1)
        self.assertIs(proof_str_bad["definitive_mojang_only"], False)

    def test_non_exact_partial_markers_rejected_even_with_valid_proof(self) -> None:
        bad_markers = (
            SYNTH_MAC_PREFIX + "p",
            "/users/pr",
            "/users/a",
            "/users/p/",
            "/users/private",
            SYNTH_HOME_PREFIX + "p",
            "/users/p; extra",
            "/users/profiles/x",
        )
        for marker in bad_markers:
            with self.subTest(marker=marker):
                out = OBSERVED_PROXY_026.replace(": /users/p\n", f": {marker}\n")
                res = _classify_proxy_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (marker, res))
                self.assertEqual(res["classified_mojang_users_fp"], [])

        # Trailing extra text after /users/p (e.g. ": /users/p trailing") must also fail.
        out_trailing = OBSERVED_PROXY_026.replace(": /users/p\n", ": /users/p trailing\n")
        self.assertEqual(_classify_proxy_026(out_trailing)["status"], "unclassified_failure")

    def test_partial_marker_wrong_artifact_or_extra_blocker_rejected(self) -> None:
        # : /users/p on xbeichen or xb_pregen (zero Mojang hits) -> REJECT.
        out_main = (
            "FAIL  xbeichen [leak] a private reference in xbeichen's strings: /users/p\n"
            "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (5493971 decoded)\n"
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
        )
        self.assertEqual(_classify_xbeichen_026(out_main, exit_code=1)["status"], "unclassified_failure")

        # Even WITH forged valid proof + Mojang hits, non-proxy xbeichen MUST reject!
        valid_proof = _make_valid_proxy_proof()
        self.assertEqual(
            _classify_xbeichen_026(
                out_main,
                exit_code=1,
                mojang_hits=[MOJANG_URL, MOJANG_PATH],
                proof=valid_proof,
            )["status"],
            "unclassified_failure",
        )
        # Spoofed artifact name plugins/xbeichen_proxy MUST reject!
        self.assertEqual(
            _classify_proxy_026(
                out_main.replace("xbeichen", "plugins/xbeichen_proxy"),
                artifact_name="plugins/xbeichen_proxy",
            )["status"],
            "unclassified_failure",
        )

        out_pregen = (
            "FAIL  xb_pregen [leak] a private reference in xb_pregen's strings: /users/p\n"
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
        )
        r_pregen = pl.classify_blood_dev_output(
            artifact_name="xb_pregen",
            is_awslc_app=False,
            is_proxy_app=False,
            exit_code=1,
            combined_output=out_pregen,
            binary_mojang_users_hits=[],
            binary_unexpected_users_hits=[],
            binary_dynamic_openssl_needed=[],
            binary_private_path_hits=[],
            binary_users_proof=None,
        )
        self.assertEqual(r_pregen["status"], "unclassified_failure")

        # Mismatched artifact name inside xbeichen_proxy output -> REJECT.
        out_mismatch_1 = OBSERVED_PROXY_026.replace(
            "FAIL  xbeichen_proxy [leak] a private reference in xbeichen_proxy's strings: /users/p",
            "FAIL  xbeichen [leak] a private reference in xbeichen's strings: /users/p",
        )
        self.assertEqual(_classify_proxy_026(out_mismatch_1)["status"], "unclassified_failure")

        out_mismatch_2 = OBSERVED_PROXY_026.replace(
            "in xbeichen_proxy's strings: /users/p",
            "in xbeichen's strings: /users/p",
        )
        self.assertEqual(_classify_proxy_026(out_mismatch_2)["status"], "unclassified_failure")

        # Extra blocker keyword on line -> REJECT.
        for kw in ("glibc", "libssl.so.3", "avx"):
            with self.subTest(keyword=kw):
                out_kw = OBSERVED_PROXY_026.replace(
                    "a private reference in xbeichen_proxy's strings: /users/p",
                    f"a private reference ({kw}) in xbeichen_proxy's strings: /users/p",
                )
                self.assertEqual(_classify_proxy_026(out_kw)["status"], "unclassified_failure")

    def test_full_mojang_line_revoked_when_private_hits_or_bad_proof(self) -> None:
        legacy_out = (
            "FAIL: private path pattern matched: /users/profiles/minecraft/\n"
            "release-check: failed (1 error)\n"
        )
        r_priv = _classify_proxy_026(
            legacy_out,
            private_hits=[f"[{SYNTH_HOME_PREFIX}] {SYNTH_HOME_PATH}"],
        )
        self.assertEqual(r_priv["status"], "unclassified_failure", r_priv)
        self.assertEqual(r_priv["classified_mojang_users_fp"], [])

        bad_proof = _make_valid_proxy_proof()
        bad_proof["raw_private_path_count"] = 1
        bad_proof["definitive_mojang_only"] = False
        r_bad_proof = _classify_proxy_026(legacy_out, proof=bad_proof)
        self.assertEqual(r_bad_proof["status"], "unclassified_failure", r_bad_proof)
        self.assertEqual(r_bad_proof["classified_mojang_users_fp"], [])

        # Also check 0.0.26 structured full Mojang line revoked when private_hits non-empty.
        out_026_full = OBSERVED_PROXY_026.replace(
            ": /users/p\n",
            ": /users/profiles/minecraft/\n",
        )
        r_026_priv = _classify_proxy_026(
            out_026_full,
            private_hits=[f"[{SYNTH_HOME_PREFIX}] {SYNTH_HOME_PATH}"],
        )
        self.assertEqual(r_026_priv["status"], "unclassified_failure", r_026_priv)

        # Full Mojang line with trailing skip/warning/error clause must fail closed.
        for suffix in (" (skipped partial scan)", " (plus 1 warning)", "; 1 error"):
            with self.subTest(full_mojang_suffix=suffix):
                out_sfx = OBSERVED_PROXY_026.replace(
                    ": /users/p\n",
                    f": /users/profiles/minecraft/{suffix}\n",
                )
                r_sfx = _classify_proxy_026(out_sfx)
                self.assertEqual(r_sfx["status"], "unclassified_failure", (suffix, r_sfx))
                self.assertEqual(r_sfx["classified_mojang_users_fp"], [])

                leg_sfx = (
                    f"FAIL: private path pattern matched: /users/profiles/minecraft/{suffix}\n"
                    "release-check: failed (1 error)\n"
                )
                r_leg_sfx = _classify_proxy_026(leg_sfx)
                self.assertEqual(r_leg_sfx["status"], "unclassified_failure", (suffix, r_leg_sfx))
                self.assertEqual(r_leg_sfx["classified_mojang_users_fp"], [])


class TestNovelFailuresAndPolicyHardening(unittest.TestCase):
    def test_novel_deps_lines_mentioning_openssl3_rejected(self) -> None:
        bad_deps_lines = (
            "FAIL  xbeichen [deps] libssl.so.3 requires symbol version OPENSSL_3.4",
            "FAIL  xbeichen [deps] DT_NEEDED names /opt/custom/libssl.so.3",
            "FAIL  xbeichen [deps] libssl.so.3 triggers executable stack",
            "FAIL  xbeichen [deps] libssl.so.3 not found",
            "FAIL  xbeichen [deps] DT_NEEDED names libssl.so.3 and libz.so.1, "
            "which is not a system library a portable asset may need",
            "FAIL  xbeichen [isa] libssl.so.3 unexpected instruction",
            "FAIL  xbeichen [sig] libssl.so.3 invalid signature",
            "FAIL  xbeichen [leak] libssl.so.3 leaked path",
            "FAIL  xb_pregen [deps] DT_NEEDED names libssl.so.3, "
            "which is not a system library a portable asset may need",
            "FAIL  xbeichen [deps] DT_NEEDED names libssl.so.3, "
            "which is not a system library a portable asset may need (and missing rpath)",
            "FAIL  xbeichen [deps] DT_NEEDED names libcrypto.so.3, GLIBC_2.39 required",
        )
        for bad in bad_deps_lines:
            with self.subTest(bad=bad):
                out = (
                    f"{bad}\n"
                    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (100 decoded)\n"
                    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
                )
                res = _classify_xbeichen_026(out, exit_code=1)
                self.assertEqual(res["status"], "unclassified_failure", (bad, res))

    def test_openssl3_deps_on_pure_app_or_plugin_rejected(self) -> None:
        for artifact in ("xb_pregen", "plugins/xb_plugin_chat.so"):
            with self.subTest(artifact=artifact):
                out = (
                    f"FAIL  {artifact} [deps] DT_NEEDED names libcrypto.so.3, "
                    "which is not a system library a portable asset may need\n"
                    f"ok    {artifact} [isa] zero AVX/VEX/BMI instructions (100 decoded)\n"
                    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
                )
                res = pl.classify_blood_dev_output(
                    artifact_name=artifact,
                    is_awslc_app=False,
                    is_proxy_app=False,
                    exit_code=1,
                    combined_output=out,
                    binary_mojang_users_hits=[],
                    binary_unexpected_users_hits=[],
                    binary_dynamic_openssl_needed=[],
                )
                self.assertEqual(res["status"], "unclassified_failure", res)

    def test_dynamic_openssl_and_awslc_deps_always_rejected(self) -> None:
        for soname in (
            "libssl.so.3",
            "libcrypto.so.3",
            "libssl.so.1.1",
            "libcrypto.so",
            "libanomaly_awslc_ssl.so",
            "libanomaly_awslc_crypto.so.1",
        ):
            with self.subTest(soname=soname):
                out = (
                    f"FAIL  xbeichen [deps] DT_NEEDED names {soname}, "
                    "which is not a system library a portable asset may need\n"
                    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (100 decoded)\n"
                    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
                )
                res = _classify_xbeichen_026(out, exit_code=1, dyn_ossl_needed=[soname])
                self.assertEqual(res["status"], "unclassified_failure", res)
                self.assertEqual(len(res["rejected_dynamic_openssl"]), 1, res)

    def test_novel_isa_glibc_rpath_leak_and_unknown_tag_rejected(self) -> None:
        bad_lines = (
            "FAIL  xbeichen [isa] found 3 AVX2 instructions",
            "WARN  xbeichen [isa] dispatched AVX2/VEX/BMI instructions detected",
            "FAIL  xbeichen [glibc] symbol requires GLIBC_2.39 (max 2.38)",
            "FAIL  xbeichen [rpath] embedded DT_RUNPATH found",
            "FAIL  xbeichen [leak] docs name unreleased tooling",
            "FAIL  xbeichen [leak] a private reference in 1 text doc(s): " + SYNTH_HOME_PATH,
            "FAIL  xbeichen [leak] a private reference in xbeichen's strings: "
            + SYNTH_HOME_PREFIX + "runner/work/awslc/awslc/.build/src/aws-lc/crypto/asn1/a_bitstr.c",
            "FAIL  xbeichen [check] unexpected failure condition",
        )
        for bad in bad_lines:
            with self.subTest(bad=bad):
                out = (
                    f"{bad}\n"
                    "ok    xbeichen [isa] zero AVX/VEX/BMI instructions (100 decoded)\n"
                    "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
                )
                res = _classify_xbeichen_026(out, exit_code=1)
                self.assertEqual(res["status"], "unclassified_failure", (bad, res))

    def test_scan_strings_text_does_not_skip_unexpected_users_on_private_match(self) -> None:
        sample = "\n".join(
            [
                SYNTH_MAC_USERS_P,
                f"{SYNTH_HOME_PATH} /users/alice/secret",
                f"{SYNTH_HOME_PATH} {MOJANG_PATH}",
                f"/opt/local-secret {SYNTH_MAC_USERS_P}",
                MOJANG_URL,
            ]
        )
        scan = pl._scan_strings_text(sample, forbidden_local_paths=("/opt/local-secret",))
        self.assertTrue(scan["private_path_hits"], scan)
        self.assertTrue(scan["unexpected_users_hits"], scan)
        # All 4 lines containing mixed/lowercase user-path markers with private paths must appear in unexpected_users_hits.
        self.assertGreaterEqual(len(scan["unexpected_users_hits"]), 4, scan)
        self.assertEqual(scan["mojang_users_hits"], [MOJANG_URL])
        self.assertTrue(
            any(SYNTH_MAC_USERS_P in item for item in scan["unexpected_users_hits"]),
            scan,
        )

    def test_self_hygiene_no_private_paths_or_run_ids(self) -> None:
        content = Path(__file__).read_text(encoding="utf-8")
        forbidden_tokens = (
            SYNTH_HOME_PREFIX,
            SYNTH_MAC_PREFIX,
            SYNTH_ROOT_PREFIX,
            SYNTH_MNT_E_PREFIX,
            SYNTH_MNT_C_PREFIX,
            SYNTH_WIN_USERS_PREFIX,
            "".join([".local/", "state/"]),
            "".join([".blood/", "toolchains"]),
        )
        for token in forbidden_tokens:
            with self.subTest(token=token):
                self.assertNotIn(token, content, f"forbidden literal leaked into test file: {token!r}")


class TestPregen026DepsAndPassFooter(unittest.TestCase):
    def test_full_realistic_026_pregen_exit0_fixture(self) -> None:
        res = _classify_pregen_026(FULL_PREGEN_026_OK)
        self.assertEqual(res["raw_exit_code"], 0)
        self.assertEqual(res["status"], "pass", res)
        self.assertEqual(len(res["classified_ok_records"]), 13, res)
        self.assertEqual(len(res["classified_summary_footers"]), 1, res)
        self.assertIs(res["footer_validation"]["valid"], True, res)
        self.assertEqual(res["footer_validation"]["format"], "pass", res)
        self.assertEqual(res["unclassified_failures"], [], res)
        self.assertTrue(
            any("[deps] 2 DT_NEEDED" in rec for rec in res["classified_ok_records"]),
            res,
        )

        # CRLF line endings must parse identically.
        res_crlf = _classify_pregen_026(FULL_PREGEN_026_OK.replace("\n", "\r\n"))
        self.assertEqual(res_crlf["status"], "pass", res_crlf)
        self.assertEqual(len(res_crlf["classified_ok_records"]), 13)
        self.assertEqual(len(res_crlf["classified_summary_footers"]), 1)
        self.assertIs(res_crlf["footer_validation"]["valid"], True)

        # Synthetic home-prefixed target path in header line must be redacted cleanly
        # via target_bin_paths without masking a separate leaked path on line 1.
        synth_pregen_home = SYNTH_HOME_PREFIX + "runner/bundle/xb_pregen"
        out_redacted = FULL_PREGEN_026_OK.replace(SYNTH_TARGET_PREGEN, synth_pregen_home)
        res_redacted = _classify_pregen_026(
            out_redacted,
            target_bin_paths=(synth_pregen_home,),
        )
        self.assertEqual(res_redacted["status"], "pass", res_redacted)
        self.assertEqual(len(res_redacted["classified_ok_records"]), 13)
        self.assertEqual(len(res_redacted["classified_summary_footers"]), 1)
        self.assertIs(res_redacted["footer_validation"]["valid"], True)

        other_leak = SYNTH_HOME_PREFIX + "builder/other/xb_pregen"
        out_unredacted = FULL_PREGEN_026_OK.replace(SYNTH_TARGET_PREGEN, other_leak)
        res_leak = _classify_pregen_026(
            out_unredacted,
            target_bin_paths=(synth_pregen_home,),
        )
        self.assertEqual(res_leak["status"], "unclassified_failure", res_leak)
        self.assertTrue(res_leak["unclassified_failures"])

    def test_full_realistic_026_three_app_replay_evaluate_profiles(self) -> None:
        r_pregen = _classify_pregen_026(FULL_PREGEN_026_OK)
        r_pregen["artifact"] = "xb_pregen"
        self.assertEqual(r_pregen["raw_exit_code"], 0)
        self.assertEqual(r_pregen["status"], "pass", r_pregen)
        self.assertEqual(len(r_pregen["classified_ok_records"]), 13)
        self.assertEqual(len(r_pregen["classified_summary_footers"]), 1)
        self.assertIs(r_pregen["footer_validation"]["valid"], True)
        self.assertEqual(r_pregen["unclassified_failures"], [])

        r_main = _classify_xbeichen_026(
            FULL_XBEICHEN_026,
            exit_code=0,
            target_bin_paths=(SYNTH_TARGET_MAIN,),
        )
        r_main["artifact"] = "xbeichen"
        self.assertEqual(r_main["raw_exit_code"], 0)
        self.assertEqual(r_main["status"], "pass", r_main)
        self.assertEqual(r_main["rejected_dynamic_openssl"], [])
        self.assertEqual(len(r_main["classified_mojang_users_fp"]), 0)
        self.assertEqual(len(r_main["classified_ok_records"]), 13)
        self.assertEqual(len(r_main["classified_summary_footers"]), 1)
        self.assertIs(r_main["footer_validation"]["valid"], True)
        self.assertEqual(r_main["unclassified_failures"], [])

        r_proxy = _classify_proxy_026(
            FULL_PROXY_026,
            exit_code=1,
            target_bin_paths=(SYNTH_TARGET_PROXY,),
        )
        r_proxy["artifact"] = "xbeichen_proxy"
        self.assertEqual(r_proxy["raw_exit_code"], 1)
        self.assertEqual(r_proxy["status"], "classified_blockers_only", r_proxy)
        self.assertEqual(r_proxy["rejected_dynamic_openssl"], [])
        self.assertEqual(len(r_proxy["classified_mojang_users_fp"]), 1)
        self.assertEqual(len(r_proxy["classified_ok_records"]), 11)
        self.assertEqual(len(r_proxy["classified_summary_footers"]), 1)
        self.assertIs(r_proxy["footer_validation"]["valid"], True)
        self.assertEqual(r_proxy["unclassified_failures"], [])

        bd_reports = [r_main, r_proxy, r_pregen]
        common_issues = [
            line for bd in bd_reports for line in bd.get("unclassified_failures", [])
        ]
        self.assertEqual(common_issues, [])
        apps = _make_apps(dyn_ossl_needed=[], awslc_detected=True)

        expected = (
            ("awslc", "PASS", "HOLD", pl.EXIT_OK),
            ("strict", "PASS", "HOLD", pl.EXIT_STRICT_HOLD),
            ("both", "PASS", "HOLD", pl.EXIT_STRICT_HOLD),
        )
        for prof, exp_awslc, exp_strict, exp_rc in expected:
            with self.subTest(profile=prof):
                verdict = pl.evaluate_profiles(
                    profile=prof,
                    common_issues=common_issues,
                    app_reports=apps,
                    plugin_reports=[],
                    blood_dev_reports=bd_reports,
                )
                self.assertEqual(verdict["awslc_verdict"], exp_awslc, verdict)
                self.assertEqual(verdict["strict_verdict"], exp_strict, verdict)
                self.assertEqual(verdict["exit_code"], exp_rc, verdict)
                self.assertFalse(verdict["all_bd_native_zero"], verdict)

    def test_ok_deps_positive_counts_and_static_openssl_xbeichen(self) -> None:
        for count in (1, 2, 5):
            with self.subTest(count=count):
                out = FULL_PREGEN_026_OK.replace(
                    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
                    f"ok    xb_pregen [deps] {count} {EXACT_026_OK_DEPS_SUFFIX}",
                )
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "pass", (count, res))
                self.assertEqual(len(res["classified_ok_records"]), 13, (count, res))
                self.assertEqual(len(res["classified_summary_footers"]), 1, (count, res))
                self.assertIs(res["footer_validation"]["valid"], True, (count, res))
                self.assertEqual(res["unclassified_failures"], [], (count, res))

        # Static AWS-LC xbeichen with empty binary_dynamic_openssl_needed and exit_code=0 must pass.
        ossl_empty: list[str] = []
        static_main = (
            FULL_PREGEN_026_OK.replace("xb_pregen", "xbeichen").replace(
                SYNTH_TARGET_PREGEN.replace("xb_pregen", "xbeichen"),
                SYNTH_TARGET_MAIN,
            )
        )
        res_static = _classify_xbeichen_026(
            static_main,
            exit_code=0,
            dyn_ossl_needed=ossl_empty,
            target_bin_paths=(SYNTH_TARGET_MAIN,),
        )
        self.assertEqual(res_static["status"], "pass", res_static)
        self.assertEqual(len(res_static["classified_ok_records"]), 13, res_static)
        self.assertEqual(len(res_static["classified_summary_footers"]), 1, res_static)
        self.assertIs(res_static["footer_validation"]["valid"], True, res_static)
        self.assertEqual(res_static["unclassified_failures"], [], res_static)
        self.assertEqual(ossl_empty, [])

    def test_ok_deps_wrong_artifact_rejected(self) -> None:
        for wrong_art in ("xbeichen", "xbeichen_proxy"):
            with self.subTest(checking="xb_pregen", wrong_art=wrong_art):
                out = FULL_PREGEN_026_OK.replace(
                    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
                    f"ok    {wrong_art} [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
                )
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (wrong_art, res))
                self.assertTrue(res["unclassified_failures"], (wrong_art, res))
                self.assertIs(res["footer_validation"]["valid"], False, (wrong_art, res))

        static_main = FULL_PREGEN_026_OK.replace("xb_pregen", "xbeichen").replace(
            f"ok    xbeichen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
        )
        res_main = _classify_xbeichen_026(
            static_main,
            exit_code=0,
            dyn_ossl_needed=[],
            target_bin_paths=(SYNTH_TARGET_MAIN,),
        )
        self.assertEqual(res_main["status"], "unclassified_failure", res_main)
        self.assertTrue(res_main["unclassified_failures"])

    def test_ok_deps_non_positive_or_malformed_counts_rejected(self) -> None:
        for bad_count in ("0", "00", "01", "02", "-1", "+2", "two"):
            with self.subTest(count=bad_count):
                out = FULL_PREGEN_026_OK.replace(
                    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
                    f"ok    xb_pregen [deps] {bad_count} {EXACT_026_OK_DEPS_SUFFIX}",
                )
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (bad_count, res))
                self.assertTrue(res["unclassified_failures"], (bad_count, res))
                self.assertIs(res["footer_validation"]["valid"], False, (bad_count, res))

    def test_ok_deps_altered_or_novel_text_rejected(self) -> None:
        bad_deps_lines = (
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}, libssl.so.3",
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}, libz.so.1",
            "ok    xb_pregen [deps] 2 DT_NEEDED entr(y/ies) are the C runtime, libm/libdl/libpthread/librt",
            "ok    xb_pregen [deps] 2 DT_NEEDED entries are the C runtime, libm/libdl/libpthread/librt or libgcc_s",
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX} (extra note)",
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX} trailing",
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX} skipped",
            f"OK    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
            "ok    xb_pregen [deps] all clean",
            "ok    xb_pregen [deps] no unexpected libraries",
        )
        for bad_line in bad_deps_lines:
            with self.subTest(bad_line=bad_line):
                out = FULL_PREGEN_026_OK.replace(
                    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}",
                    bad_line,
                )
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (bad_line, res))
                self.assertTrue(res["unclassified_failures"], (bad_line, res))
                self.assertIs(res["footer_validation"]["valid"], False, (bad_line, res))

    def test_proxy_ok_deps_with_independently_proved_profile_path(self) -> None:
        deps = f"ok    xbeichen_proxy [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n"
        for output in (deps + OBSERVED_PROXY_026, OBSERVED_PROXY_026.replace("blood-dev release-check:", deps + "blood-dev release-check:")):
            result = _classify_proxy_026(output)
            self.assertEqual(result["status"], "classified_blockers_only", result)
            self.assertTrue(result["footer_validation"]["valid"])
            self.assertEqual(result["raw_exit_code"], 1)
            self.assertEqual(len(result["classified_mojang_users_fp"]), 1)
        for output, kwargs in (
            (deps + OBSERVED_PROXY_026, {"use_default_proof": False}),
            (deps + OBSERVED_PROXY_026, {"dyn_ossl_needed": ["libcrypto.so.3"]}),
            (deps + OBSERVED_PROXY_026, {"exit_code": 2}),
            (deps + deps + OBSERVED_PROXY_026, {}),
            (deps + OBSERVED_PROXY_026.replace("0 skipped", "1 skipped"), {}),
            (deps + OBSERVED_PROXY_026.replace("/users/p", "/users/private"), {}),
            (deps + OBSERVED_PROXY_026.replace("1 failing", "2 failing"), {}),
        ):
            with self.subTest(output=output, kwargs=kwargs):
                rejected = _classify_proxy_026(output, **kwargs)
                self.assertEqual(rejected["status"], "unclassified_failure", rejected)

    def test_ok_deps_nonzero_exit_rejected(self) -> None:
        # Alone on exit_code=1.
        alone = f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n"
        r_alone = _classify_pregen_026(alone, exit_code=1)
        self.assertEqual(r_alone["status"], "unclassified_failure", r_alone)
        self.assertTrue(r_alone["unclassified_failures"], r_alone)
        self.assertEqual(r_alone["classified_ok_records"], [], r_alone)

        # Full pass fixture with exit_code=1.
        r_full = _classify_pregen_026(FULL_PREGEN_026_OK, exit_code=1)
        self.assertEqual(r_full["status"], "unclassified_failure", r_full)
        self.assertIs(r_full["footer_validation"]["valid"], False, r_full)

        # Alongside FAIL [deps] on xbeichen (exit_code=1).
        main_with_ok_deps = FULL_XBEICHEN_026.replace(
            "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu Nehalem\n",
            f"ok    xbeichen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n"
            "ok    xbeichen [cpu] boots under qemu-x86_64 -cpu Nehalem\n",
        )
        r_fail_deps = _classify_xbeichen_026(main_with_ok_deps, exit_code=1)
        self.assertEqual(r_fail_deps["status"], "unclassified_failure", r_fail_deps)
        self.assertTrue(r_fail_deps["unclassified_failures"], r_fail_deps)

        # Alongside FAIL [leak] on xb_pregen (exit_code=1).
        pregen_fail_leak = (
            f"FAIL  xb_pregen [leak] a private reference in xb_pregen's strings: {SYNTH_HOME_PATH}\n"
            f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n"
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload\n"
        )
        r_fail_leak = _classify_pregen_026(pregen_fail_leak, exit_code=1)
        self.assertEqual(r_fail_leak["status"], "unclassified_failure", r_fail_leak)
        self.assertTrue(r_fail_leak["unclassified_failures"], r_fail_leak)

    def test_ok_deps_contradictory_binary_ossl_needed_rejected(self) -> None:
        static_main = FULL_PREGEN_026_OK.replace("xb_pregen", "xbeichen").replace(
            SYNTH_TARGET_PREGEN.replace("xb_pregen", "xbeichen"),
            SYNTH_TARGET_MAIN,
        )
        res_main = _classify_xbeichen_026(
            static_main,
            exit_code=0,
            dyn_ossl_needed=["libcrypto.so.3"],
            target_bin_paths=(SYNTH_TARGET_MAIN,),
        )
        self.assertEqual(res_main["status"], "unclassified_failure", res_main)
        self.assertTrue(res_main["unclassified_failures"], res_main)
        self.assertIs(res_main["footer_validation"]["valid"], False, res_main)

        res_pregen = _classify_pregen_026(
            FULL_PREGEN_026_OK,
            exit_code=0,
            dyn_ossl_needed=["libssl.so.3"],
        )
        self.assertEqual(res_pregen["status"], "unclassified_failure", res_pregen)
        self.assertTrue(res_pregen["unclassified_failures"], res_pregen)
        self.assertIs(res_pregen["footer_validation"]["valid"], False, res_pregen)

    def test_ok_deps_duplicate_lines_rejected(self) -> None:
        for second_count in ("2", "3"):
            with self.subTest(second_count=second_count):
                out = FULL_PREGEN_026_OK.replace(
                    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n",
                    f"ok    xb_pregen [deps] 2 {EXACT_026_OK_DEPS_SUFFIX}\n"
                    f"ok    xb_pregen [deps] {second_count} {EXACT_026_OK_DEPS_SUFFIX}\n",
                )
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (second_count, res))
                self.assertTrue(res["unclassified_failures"], (second_count, res))
                self.assertIs(res["footer_validation"]["valid"], False, (second_count, res))

    def test_ok_deps_and_pass_footer_with_contradictory_lines_fail_all_profiles(self) -> None:
        contradictory_lines = (
            "FAIL  xb_pregen [leak] unexpected finding",
            "SKIP  xb_pregen [cpu] qemu unavailable",
            "WARN  xb_pregen [glibc] version check uncertain",
            "ERROR xb_pregen [isa] decoder error",
        )
        apps = _make_apps(dyn_ossl_needed=[], awslc_detected=True)
        for bad_line in contradictory_lines:
            with self.subTest(bad_line=bad_line):
                out = FULL_PREGEN_026_OK.replace(
                    f"\n{EXACT_026_OK_FOOTER}\n",
                    f"{bad_line}\n\n{EXACT_026_OK_FOOTER}\n",
                )
                bd = _classify_pregen_026(out, exit_code=0)
                self.assertEqual(bd["status"], "unclassified_failure", (bad_line, bd))
                self.assertTrue(bd["unclassified_failures"], (bad_line, bd))
                self.assertIs(bd["footer_validation"]["valid"], False, (bad_line, bd))
                self.assertEqual(bd["classified_summary_footers"], [], (bad_line, bd))

                for prof in ("awslc", "strict", "both"):
                    verdict = pl.evaluate_profiles(
                        profile=prof,
                        common_issues=[],
                        app_reports=apps,
                        plugin_reports=[],
                        blood_dev_reports=[bd],
                    )
                    self.assertEqual(verdict["awslc_verdict"], "FAIL", (bad_line, prof, verdict))
                    self.assertEqual(verdict["strict_verdict"], "FAIL", (bad_line, prof, verdict))
                    self.assertEqual(verdict["exit_code"], pl.EXIT_FAIL, (bad_line, prof, verdict))

    def test_pass_footer_asset_and_skipped_count_rejections(self) -> None:
        bad_footers = (
            "blood-dev release-check: ok: 0 asset(s), 0 check(s) skipped",
            "blood-dev release-check: ok: 2 asset(s), 0 check(s) skipped",
            "blood-dev release-check: ok: 01 asset(s), 0 check(s) skipped",
            "blood-dev release-check: ok: 1 asset(s), 00 check(s) skipped",
            "blood-dev release-check: ok: 1 asset(s), 1 check(s) skipped",
            "blood-dev release-check: ok: 1 asset(s), 2 check(s) skipped",
        )
        for footer in bad_footers:
            with self.subTest(footer=footer):
                out = FULL_PREGEN_026_OK.replace(EXACT_026_OK_FOOTER, footer)
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (footer, res))
                self.assertTrue(res["unclassified_failures"], (footer, res))
                self.assertIs(res["footer_validation"]["valid"], False, (footer, res))
                self.assertEqual(res["classified_summary_footers"], [], (footer, res))

    def test_pass_footer_format_case_prefix_punctuation_rejections(self) -> None:
        bad_footers = (
            f"{EXACT_026_OK_FOOTER} (extra warning)",
            f"{EXACT_026_OK_FOOTER}; 0 warnings",
            f"{EXACT_026_OK_FOOTER}.",
            "blood-dev release-check: OK: 1 asset(s), 0 check(s) skipped",
            "blood-dev release-check: PASS: 1 asset(s), 0 check(s) skipped",
            "blood-dev release-check: Ok: 1 asset(s), 0 check(s) skipped",
            "release-check: ok: 1 asset(s), 0 check(s) skipped",
            "ok: 1 asset(s), 0 check(s) skipped",
            "blood-dev release-check: ok 1 asset(s), 0 check(s) skipped",
            "blood-dev release-check: ok: 1 asset(s); 0 check(s) skipped",
            "blood-dev release-check: ok: 1 asset(s) 0 check(s) skipped",
        )
        for footer in bad_footers:
            with self.subTest(footer=footer):
                out = FULL_PREGEN_026_OK.replace(EXACT_026_OK_FOOTER, footer)
                res = _classify_pregen_026(out)
                self.assertEqual(res["status"], "unclassified_failure", (footer, res))
                self.assertTrue(res["unclassified_failures"], (footer, res))
                self.assertEqual(res["classified_summary_footers"], [], (footer, res))

    def test_pass_footer_nonzero_exit_rejected(self) -> None:
        # Footer alone on exit_code=1.
        r_alone = _classify_pregen_026(f"{EXACT_026_OK_FOOTER}\n", exit_code=1)
        self.assertEqual(r_alone["status"], "unclassified_failure", r_alone)
        self.assertIs(r_alone["footer_validation"]["valid"], False, r_alone)

        # Footer alongside classified FAIL line on exit_code=1.
        out_fail = (
            "FAIL  xbeichen [deps] DT_NEEDED names libcrypto.so.3, "
            "which is not a system library a portable asset may need\n"
            f"{EXACT_026_OK_FOOTER}\n"
        )
        r_fail = _classify_xbeichen_026(out_fail, exit_code=1)
        self.assertEqual(r_fail["status"], "unclassified_failure", r_fail)
        self.assertIs(r_fail["footer_validation"]["valid"], False, r_fail)

    def test_pass_footer_only_or_unvalidated_lines_only_rejected(self) -> None:
        unvalidated_only = (
            f"{SYNTH_TARGET_PREGEN}  (xb_pregen, linux-x86_64-baseline, binary)\n"
            "ok    xb_pregen [mystery] unrecognized positive status\n"
            "NOTE  xb_pregen [cpu] emulation unavailable\n"
            "\n"
            f"{EXACT_026_OK_FOOTER}\n"
        )
        for label, out in (
            ("footer_only", f"{EXACT_026_OK_FOOTER}\n"),
            ("unvalidated_lines_only", unvalidated_only),
        ):
            with self.subTest(case=label):
                res = _classify_pregen_026(out, exit_code=0)
                self.assertEqual(res["classified_ok_records"], [], (label, res))
                self.assertEqual(res["status"], "unclassified_failure", (label, res))
                self.assertTrue(res["unclassified_failures"], (label, res))
                self.assertIs(res["footer_validation"]["valid"], False, (label, res))
                self.assertEqual(res["classified_summary_footers"], [], (label, res))

    def test_pass_footer_duplicate_and_conflicting_footers_rejected(self) -> None:
        extra_footers = (
            EXACT_026_OK_FOOTER,
            "blood-dev release-check: FAILED: 1 failing check(s), 0 skipped; do not upload",
            "release-check: failed (1 error)",
            "blood-dev release-check: PASS: 0 failing check(s), 0 skipped",
        )
        for extra in extra_footers:
            with self.subTest(extra=extra):
                out = FULL_PREGEN_026_OK + f"{extra}\n"
                res = _classify_pregen_026(out, exit_code=0)
                self.assertEqual(res["status"], "unclassified_failure", (extra, res))
                self.assertTrue(res["unclassified_failures"], (extra, res))
                self.assertIs(res["footer_validation"]["valid"], False, (extra, res))
                self.assertEqual(res["classified_summary_footers"], [], (extra, res))


if __name__ == "__main__":
    unittest.main()
