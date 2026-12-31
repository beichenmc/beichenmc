#!/usr/bin/env python3
"""Offline unit tests for tools/check_c11_syntax.py."""

from __future__ import annotations

import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_c11_syntax as mod

LINUX_X64_SHA = "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
LINUX_ARM64_SHA = "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
WINDOWS_X64_SHA = "8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3"

ARCHIVES_BLOCK = f"""
        archives: [
            Archive {{
                target: "linux-x64"
                url: "https://anoma.ly/release/awslc/files/{LINUX_X64_SHA}/awslc-5.19.0-1-linux-x64.tar.gz"
                sha256: "{LINUX_X64_SHA}"
            }},
            Archive {{
                target: "linux-arm64"
                url: "https://anoma.ly/release/awslc/files/{LINUX_ARM64_SHA}/awslc-5.19.0-1-linux-arm64.tar.gz"
                sha256: "{LINUX_ARM64_SHA}"
            }},
            Archive {{
                target: "windows-x64"
                url: "https://anoma.ly/release/awslc/files/{WINDOWS_X64_SHA}/awslc-5.19.0-1-windows-x64.zip"
                sha256: "{WINDOWS_X64_SHA}"
            }},
        ]
"""


def _write_manifest(pkg_dir: Path, name: str, linux_libs: str, archives: str = ARCHIVES_BLOCK) -> None:
    pkg_dir.mkdir(parents=True, exist_ok=True)
    (pkg_dir / "package.blood").write_text(
        f'''Package {{
    name: "{name}"
    version: "0.1.0"
    ffi: Ffi {{
        symbols: ["fn_a"]
{archives}
        linux: Link {{
            c_sources: ["shim.c"]
            libs: {linux_libs}
        }}
    }}
}}
''',
        encoding="utf-8",
    )


def _write_fake_awslc_dir(root: Path, target: str = "linux-x64", prefix: str = "anomaly_awslc") -> Path:
    ossl = root / "include" / "openssl"
    ossl.mkdir(parents=True, exist_ok=True)
    (ossl / "ssl.h").write_text("/* fake awslc ssl.h */\nint fake_ssl_ok(void);\n", encoding="utf-8")
    (ossl / "crypto.h").write_text("/* fake awslc crypto.h */\nint fake_crypto_ok(void);\n", encoding="utf-8")
    (ossl / "evp.h").write_text("/* fake awslc evp.h */\nint fake_evp_ok(void);\n", encoding="utf-8")
    (root / "lib").mkdir(parents=True, exist_ok=True)
    (root / "metadata.json").write_text(
        f'{{"target": "{target}", "upstream": {{"aws-lc": {{"symbol_prefix": "{prefix}"}}}}}}\n',
        encoding="utf-8",
    )
    return root


def _make_targz(tar_path: Path, entries: dict[str, bytes], symlink: tuple[str, str] | None = None) -> str:
    with tarfile.open(tar_path, "w:gz") as tf:
        for name, data in entries.items():
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            info.mode = 0o644
            tf.addfile(info, io.BytesIO(data))
        if symlink is not None:
            link_name, link_target = symlink
            sinfo = tarfile.TarInfo(name=link_name)
            sinfo.type = tarfile.SYMTYPE
            sinfo.linkname = link_target
            tf.addfile(sinfo)
    return hashlib.sha256(tar_path.read_bytes()).hexdigest()


def _find_cc() -> str | None:
    for cand in ("clang-19", "clang"):
        found = shutil.which(cand)
        if found:
            return found
    return None


class CheckC11SyntaxTests(unittest.TestCase):
    def test_select_pinned_archive_accepts_consistent_manifests(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            for pkg, libs in (
                ("xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]'),
                ("xb_plugins", '["dl", "pthread", "anomaly_awslc_crypto"]'),
            ):
                pdir = repo / "pkg" / pkg
                _write_manifest(pdir, pkg, libs)
                (pdir / "shim.c").write_text("#include <openssl/evp.h>\nint ok(void){return 0;}\n", encoding="utf-8")

            sources = mod.discover_c_sources(repo, None)
            spec, ossl_srcs = mod.select_pinned_archive(repo, sources, "linux-x64")
            self.assertEqual(spec.sha256, LINUX_X64_SHA)
            self.assertEqual(len(ossl_srcs), 2)

            spec_arm, _ = mod.select_pinned_archive(repo, sources, "linux-arm64")
            self.assertEqual(spec_arm.sha256, LINUX_ARM64_SHA)

    def test_rejects_system_openssl_libs(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            pdir = repo / "pkg" / "xb_ossl"
            _write_manifest(pdir, "xb_ossl", '["ssl", "crypto"]')
            (pdir / "shim.c").write_text("#include <openssl/ssl.h>\n", encoding="utf-8")
            with self.assertRaisesRegex(mod.CheckError, "forbidden system OpenSSL libs"):
                mod.select_pinned_archive(repo, mod.discover_c_sources(repo, None), "linux-x64")

    def test_rejects_missing_or_conflicting_archive(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            pdir = repo / "pkg" / "xb_ossl"
            _write_manifest(pdir, "xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]', archives="")
            (pdir / "shim.c").write_text("#include <openssl/ssl.h>\n", encoding="utf-8")
            with self.assertRaisesRegex(mod.CheckError, "missing pinned AWS-LC Archive"):
                mod.select_pinned_archive(repo, mod.discover_c_sources(repo, None), "linux-x64")

        with tempfile.TemporaryDirectory() as td:
            repo = Path(td)
            a = repo / "pkg" / "xb_ossl"
            b = repo / "pkg" / "xb_http_tls"
            _write_manifest(a, "xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]')
            other_sha = "1" * 64
            bad_archives = ARCHIVES_BLOCK.replace(LINUX_X64_SHA, other_sha)
            _write_manifest(b, "xb_http_tls", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]', archives=bad_archives)
            (a / "shim.c").write_text("#include <openssl/ssl.h>\n", encoding="utf-8")
            (b / "shim.c").write_text("#include <openssl/ssl.h>\n", encoding="utf-8")
            with self.assertRaisesRegex(mod.CheckError, "conflicting AWS-LC Archive"):
                mod.select_pinned_archive(repo, mod.discover_c_sources(repo, None), "linux-x64")

    def test_rejects_non_official_url(self) -> None:
        spec = mod.ArchiveSpec(
            target="linux-x64",
            url=f"https://example.invalid/{LINUX_X64_SHA}/awslc-5.19.0-1-linux-x64.tar.gz",
            sha256=LINUX_X64_SHA,
        )
        with self.assertRaisesRegex(mod.CheckError, "Archive url must start with"):
            mod.validate_archive_spec(spec, Path("package.blood"))

        spec_userinfo = mod.ArchiveSpec(
            target="linux-x64",
            url=f"https://user@anoma.ly/release/awslc/files/{LINUX_X64_SHA}/awslc-5.19.0-1-linux-x64.tar.gz",
            sha256=LINUX_X64_SHA,
        )
        with self.assertRaisesRegex(mod.CheckError, "userinfo"):
            mod.validate_archive_spec(spec_userinfo, Path("package.blood"))

    def test_pkg_cache_resolution_and_miss(self) -> None:
        spec = mod.ArchiveSpec(
            target="linux-x64",
            url=f"https://anoma.ly/release/awslc/files/{LINUX_X64_SHA}/awslc-5.19.0-1-linux-x64.tar.gz",
            sha256=LINUX_X64_SHA,
        )
        with tempfile.TemporaryDirectory() as td:
            pkg_cache = Path(td) / "pkgs"
            with self.assertRaisesRegex(mod.CheckError, "missing from"):
                mod.resolve_awslc_root(spec, None, pkg_cache, None, None, fetch=False)
            slot = _write_fake_awslc_dir(pkg_cache / "native" / LINUX_X64_SHA)
            got = mod.resolve_awslc_root(spec, None, pkg_cache, None, None, fetch=False)
            self.assertEqual(got, slot.resolve())

    def test_extract_verified_targz_checks_sha_and_rejects_traversal_and_symlinks(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            tar_ok = base / "ok.tar.gz"
            entries = {
                "awslc-5.19.0-1-linux-x64/include/openssl/ssl.h": b"int a;\n",
                "awslc-5.19.0-1-linux-x64/include/openssl/crypto.h": b"int b;\n",
                "awslc-5.19.0-1-linux-x64/include/openssl/evp.h": b"int c;\n",
                "awslc-5.19.0-1-linux-x64/metadata.json": b'{"target":"linux-x64","upstream":{"aws-lc":{"symbol_prefix":"anomaly_awslc"}}}',
            }
            sha_ok = _make_targz(tar_ok, entries)
            slot = mod.extract_verified_targz(tar_ok, sha_ok, base / "cache", "linux-x64")
            self.assertTrue((slot / "include" / "openssl" / "ssl.h").is_file())

            with self.assertRaisesRegex(mod.CheckError, "SHA-256 mismatch"):
                mod.extract_verified_targz(tar_ok, "0" * 64, base / "cache2", "linux-x64")

            tar_trav = base / "trav.tar.gz"
            sha_trav = _make_targz(tar_trav, {"../escape.h": b"bad"})
            with self.assertRaisesRegex(mod.CheckError, "parent traversal"):
                mod.extract_verified_targz(tar_trav, sha_trav, base / "cache3", "linux-x64")

            tar_sym = base / "sym.tar.gz"
            sym_entries = dict(entries)
            sha_sym = _make_targz(tar_sym, sym_entries, symlink=("awslc-5.19.0-1-linux-x64/include/openssl/evil.h", "/usr/include/openssl/ssl.h"))
            with self.assertRaisesRegex(mod.CheckError, "non-regular entry"):
                mod.extract_verified_targz(tar_sym, sha_sym, base / "cache4", "linux-x64")

    def test_verify_depfile_headers_rejects_system_openssl_and_accepts_awslc(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            awslc_dir = _write_fake_awslc_dir(Path(td) / "awslc")
            inc = (awslc_dir / "include").resolve()
            src = Path(td) / "shim.c"
            src.write_text("#include <openssl/ssl.h>\n", encoding="utf-8")

            hits = mod.verify_depfile_headers(
                [str(src), str(inc / "openssl" / "ssl.h"), "/usr/include/stdint.h"],
                inc,
                src,
                expect_openssl=True,
            )
            self.assertEqual(hits, 1)

            with self.assertRaisesRegex(mod.CheckError, "system OpenSSL header"):
                mod.verify_depfile_headers(
                    [str(src), "/usr/include/openssl/ssl.h"],
                    inc,
                    src,
                    expect_openssl=True,
                )

            with self.assertRaisesRegex(mod.CheckError, "resolved none under"):
                mod.verify_depfile_headers(
                    [str(src), "/usr/include/stdint.h"],
                    inc,
                    src,
                    expect_openssl=True,
                )

    def test_end_to_end_clang_selects_awslc_and_blocks_system_shadow(self) -> None:
        cc = _find_cc()
        if cc is None:
            self.skipTest("clang not available")
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            repo = base / "repo"
            pdir = repo / "pkg" / "xb_ossl"
            _write_manifest(pdir, "xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]')
            (pdir / "shim.c").write_text(
                "#include <openssl/ssl.h>\n#include <openssl/evp.h>\nint use_it(void){return fake_ssl_ok() + fake_evp_ok();}\n",
                encoding="utf-8",
            )
            awslc_dir = _write_fake_awslc_dir(base / "awslc")
            spec, resolved, count, hits = mod.check_sources(
                repo_root=repo,
                target="linux-x64",
                cc=cc,
                awslc_dir=awslc_dir,
            )
            self.assertEqual(spec.sha256, LINUX_X64_SHA)
            self.assertEqual(resolved, awslc_dir.resolve())
            self.assertEqual(count, 1)
            self.assertGreaterEqual(hits, 2)

            # Simulate a shim that pulls an unprefixed header missing from AWS-LC
            # via a fake system OpenSSL directory on CPATH.
            fake_sys = base / "fake_sys"
            (fake_sys / "openssl").mkdir(parents=True)
            (fake_sys / "openssl" / "core_names.h").write_text("/* system-only header */\n", encoding="utf-8")
            (pdir / "shim.c").write_text(
                "#include <openssl/ssl.h>\n#include <openssl/core_names.h>\nint bad(void){return 0;}\n",
                encoding="utf-8",
            )
            old_cpath = os.environ.get("CPATH")
            os.environ["CPATH"] = str(fake_sys)
            try:
                with self.assertRaisesRegex(mod.CheckError, "OpenSSL header"):
                    mod.check_sources(
                        repo_root=repo,
                        target="linux-x64",
                        cc=cc,
                        awslc_dir=awslc_dir,
                    )
            finally:
                if old_cpath is None:
                    os.environ.pop("CPATH", None)
                else:
                    os.environ["CPATH"] = old_cpath

    def test_validate_awslc_dir_rejects_system_root_and_wrong_prefix(self) -> None:
        with self.assertRaisesRegex(mod.CheckError, "system directory"):
            mod.validate_awslc_dir(Path("/usr"), "linux-x64")

        with tempfile.TemporaryDirectory() as td:
            bad = _write_fake_awslc_dir(Path(td) / "bad", prefix="openssl")
            with self.assertRaisesRegex(mod.CheckError, "symbol_prefix mismatch"):
                mod.validate_awslc_dir(bad, "linux-x64")

            wrong_target = _write_fake_awslc_dir(Path(td) / "wrong", target="linux-arm64")
            with self.assertRaisesRegex(mod.CheckError, "target mismatch"):
                mod.validate_awslc_dir(wrong_target, "linux-x64")


if __name__ == "__main__":
    unittest.main()
