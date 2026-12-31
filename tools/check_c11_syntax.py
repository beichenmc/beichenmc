#!/usr/bin/env python3
"""Check C11 shims strictly against manifest-pinned AWS-LC headers.

Reads ``package.blood`` manifests for packages containing C sources, validates
pinned ``Ffi.archives`` entries pointing at the official AWS-LC archive origin,
resolves an unpacked AWS-LC root (from ``--awslc-dir``, ``--pkg-cache``, or
``--fetch`` with SHA-256 verification and safe extraction), runs C11
``-fsyntax-only`` with ``-MD`` dependency output, and fails if any resolved
``openssl/`` header originates outside the selected AWS-LC include tree.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import posixpath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from typing import Sequence

OFFICIAL_PREFIX = "https://anoma.ly/release/awslc/files/"
ALLOWED_TARGETS = ("linux-x64", "linux-arm64", "windows-x64")
REQUIRED_HEADERS = (
    "include/openssl/ssl.h",
    "include/openssl/crypto.h",
    "include/openssl/evp.h",
)
SYSTEM_FORBIDDEN_ROOTS = (
    "/",
    "/usr",
    "/usr/include",
    "/usr/local",
    "/usr/local/include",
)
FORBIDDEN_OSSL_LIBS = frozenset({"ssl", "crypto", "libssl", "libcrypto"})
AWSLC_LIBS = frozenset({"anomaly_awslc_ssl", "anomaly_awslc_crypto"})
EXPECTED_PREFIX = "anomaly_awslc"
VERIFIED_RECEIPT = ".verified-awslc-sha256"
MAX_ARCHIVE_BYTES = 256 * 1024 * 1024
MAX_EXTRACTED_BYTES = 512 * 1024 * 1024

_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
_ARCHIVE_NAME_RE = re.compile(
    r"^awslc-[0-9A-Za-z._-]+-(linux-x64|linux-arm64|windows-x64)\.(tar\.gz|zip)$"
)
_OPENSSL_INCLUDE_RE = re.compile(r'#\s*include\s*[<"]openssl/')
_SYS_OPENSSL_PATH_RE = re.compile(
    r"^(/usr/include/openssl/|/usr/local/include/openssl/|/usr/include/[^/]+/openssl/)"
)


class CheckError(RuntimeError):
    """Fail-closed validation or syntax-check error."""


@dataclass(frozen=True)
class ArchiveSpec:
    target: str
    url: str
    sha256: str


@dataclass(frozen=True)
class ManifestFfi:
    path: Path
    archives: tuple[ArchiveSpec, ...]
    libs: frozenset[str]


def _strip_comments(text: str) -> str:
    """Replace line and block comments with spaces, preserving string literals."""
    out: list[str] = []
    i = 0
    n = len(text)
    in_str = False
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if in_str:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(nxt)
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            out.append(ch)
            i += 1
        elif ch == "/" and nxt == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
        elif ch == "/" and nxt == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                if text[i] == "\n":
                    out.append("\n")
                i += 1
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def _find_matching(text: str, start: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    i = start
    n = len(text)
    in_str = False
    while i < n:
        ch = text[i]
        if in_str:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
        elif ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    raise CheckError(f"unbalanced {open_ch}...{close_ch} in manifest")


def _extract_field_string(block: str, field: str) -> str | None:
    m = re.search(rf'\b{re.escape(field)}\s*:\s*"((?:\\.|[^"\\])*)"', block)
    if not m:
        return None
    raw = m.group(1)
    try:
        return json.loads(f'"{raw}"')
    except json.JSONDecodeError as exc:
        raise CheckError(f"invalid string literal for field '{field}': {exc}") from exc


def parse_manifest_ffi(manifest_path: Path) -> ManifestFfi:
    """Parse Ffi.archives and Ffi.*.libs from a package.blood manifest."""
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise CheckError(f"manifest is not a regular file: {manifest_path}")
    text = _strip_comments(manifest_path.read_text(encoding="utf-8"))
    ffi_match = re.search(r"\bffi\s*:\s*Ffi\s*\{", text)
    if not ffi_match:
        return ManifestFfi(path=manifest_path, archives=(), libs=frozenset())

    open_brace = text.find("{", ffi_match.start())
    close_brace = _find_matching(text, open_brace, "{", "}")
    ffi_body = text[open_brace + 1 : close_brace]

    libs: set[str] = set()
    for lm in re.finditer(r"\blibs\s*:\s*\[", ffi_body):
        open_b = ffi_body.find("[", lm.start())
        close_b = _find_matching(ffi_body, open_b, "[", "]")
        arr_body = ffi_body[open_b + 1 : close_b]
        for sm in re.finditer(r'"((?:\\.|[^"\\])*)"', arr_body):
            libs.add(json.loads(f'"{sm.group(1)}"'))

    archives: list[ArchiveSpec] = []
    am = re.search(r"\barchives\s*:\s*\[", ffi_body)
    if am:
        open_b = ffi_body.find("[", am.start())
        close_b = _find_matching(ffi_body, open_b, "[", "]")
        arr_body = ffi_body[open_b + 1 : close_b]
        pos = 0
        while True:
            em = re.search(r"\bArchive\s*\{", arr_body[pos:])
            if not em:
                break
            eb_start = pos + em.end() - 1
            eb_end = _find_matching(arr_body, eb_start, "{", "}")
            entry_body = arr_body[eb_start + 1 : eb_end]
            target = _extract_field_string(entry_body, "target")
            url = _extract_field_string(entry_body, "url")
            sha256 = _extract_field_string(entry_body, "sha256")
            if not target or not url or not sha256:
                raise CheckError(
                    f"{manifest_path}: Archive entry must define target, url, and sha256"
                )
            archives.append(ArchiveSpec(target=target, url=url, sha256=sha256))
            pos = eb_end + 1

    return ManifestFfi(
        path=manifest_path, archives=tuple(archives), libs=frozenset(libs)
    )


def validate_archive_spec(spec: ArchiveSpec, manifest_path: Path) -> None:
    if spec.target not in ALLOWED_TARGETS:
        raise CheckError(f"{manifest_path}: unexpected Archive target '{spec.target}'")
    if not _SHA256_RE.match(spec.sha256):
        raise CheckError(
            f"{manifest_path}: invalid Archive sha256 for '{spec.target}': '{spec.sha256}'"
        )
    url = spec.url
    if any(ord(ch) <= 0x20 or ord(ch) == 0x7F or ch in "\\?#" for ch in url):
        raise CheckError(f"{manifest_path}: invalid characters in Archive url '{url}'")
    if not url.startswith("https://"):
        raise CheckError(f"{manifest_path}: Archive url must use https://: '{url}'")
    authority = url.split("/", 3)[2]
    if not authority or "@" in authority:
        raise CheckError(f"{manifest_path}: invalid authority or userinfo in Archive url '{url}'")
    expected_prefix = f"{OFFICIAL_PREFIX}{spec.sha256}/"
    if not url.startswith(expected_prefix):
        raise CheckError(
            f"{manifest_path}: Archive url must start with '{expected_prefix}', got '{url}'"
        )
    filename = url[len(expected_prefix) :]
    if "/" in filename:
        raise CheckError(f"{manifest_path}: unexpected path segment in Archive url '{url}'")
    m = _ARCHIVE_NAME_RE.match(filename)
    if not m or m.group(1) != spec.target:
        raise CheckError(
            f"{manifest_path}: Archive filename '{filename}' does not match target '{spec.target}'"
        )
    want_ext = ".zip" if spec.target == "windows-x64" else ".tar.gz"
    if not filename.endswith(want_ext):
        raise CheckError(
            f"{manifest_path}: Archive '{filename}' must end with '{want_ext}'"
        )


def discover_c_sources(repo_root: Path, explicit: Sequence[str] | None) -> list[Path]:
    if explicit:
        paths: list[Path] = []
        for raw in explicit:
            p = Path(raw)
            if not p.is_absolute():
                p = repo_root / p
            if p.is_symlink() or not p.is_file():
                raise CheckError(f"C source is not a regular file: {raw}")
            paths.append(p.resolve())
        return sorted(set(paths))

    found: list[Path] = []
    for pattern in ("pkg/*/*.c", "pkg/*/c_shim/*.c"):
        for p in repo_root.glob(pattern):
            if p.is_symlink():
                raise CheckError(f"symlink C source forbidden: {p}")
            if p.is_file():
                found.append(p.resolve())
    found = sorted(set(found))
    if not found:
        raise CheckError(f"no C sources found under {repo_root}/pkg")
    return found


def find_owning_manifest(repo_root: Path, c_source: Path) -> Path:
    root_real = repo_root.resolve()
    pkg_dir = root_real / "pkg"
    cur = c_source.parent
    while cur != root_real and cur != cur.parent:
        cand = cur / "package.blood"
        if cand.exists() or cand.is_symlink():
            return cand
        if cur == pkg_dir:
            break
        cur = cur.parent
    raise CheckError(f"no owning package.blood found for C source: {c_source}")


def source_includes_openssl(c_source: Path) -> bool:
    text = _strip_comments(c_source.read_text(encoding="utf-8", errors="replace"))
    return _OPENSSL_INCLUDE_RE.search(text) is not None


def select_pinned_archive(
    repo_root: Path, c_sources: Sequence[Path], target: str
) -> tuple[ArchiveSpec, list[Path]]:
    """Validate owning manifests and return the unique pinned Archive for target."""
    if target not in ALLOWED_TARGETS:
        raise CheckError(f"unsupported target '{target}'")

    openssl_sources: list[Path] = []
    seen_manifests: dict[Path, ManifestFfi] = {}
    selected: ArchiveSpec | None = None
    selected_from: Path | None = None

    for src in c_sources:
        manifest_path = find_owning_manifest(repo_root, src)
        if manifest_path not in seen_manifests:
            ffi = parse_manifest_ffi(manifest_path)
            seen_manifests[manifest_path] = ffi
        else:
            ffi = seen_manifests[manifest_path]

        bad_libs = sorted(lib for lib in ffi.libs if lib.lower() in FORBIDDEN_OSSL_LIBS)
        if bad_libs:
            raise CheckError(
                f"{manifest_path}: forbidden system OpenSSL libs declared: {', '.join(bad_libs)}"
            )

        uses_openssl = source_includes_openssl(src)
        if uses_openssl:
            openssl_sources.append(src)
        needs_awslc = uses_openssl or bool(ffi.libs & AWSLC_LIBS)

        target_specs = [a for a in ffi.archives if a.target == target]
        if len(target_specs) > 1:
            raise CheckError(
                f"{manifest_path}: duplicate Archive entries for target '{target}'"
            )
        for spec in ffi.archives:
            validate_archive_spec(spec, manifest_path)

        if needs_awslc and not target_specs:
            raise CheckError(
                f"{manifest_path}: missing pinned AWS-LC Archive entry for target '{target}'"
            )

        if target_specs:
            spec = target_specs[0]
            if selected is None:
                selected = spec
                selected_from = manifest_path
            elif spec != selected:
                raise CheckError(
                    f"conflicting AWS-LC Archive for '{target}': "
                    f"{selected_from} has {selected}, {manifest_path} has {spec}"
                )

    if selected is None:
        raise CheckError(
            f"no pinned AWS-LC Archive found for target '{target}' in owning manifests"
        )
    return selected, openssl_sources


def _reject_symlinks_under(root: Path) -> None:
    if root.is_symlink():
        raise CheckError(f"symlink AWS-LC directory forbidden: {root}")
    for rel in ("include", "include/openssl", "lib"):
        p = root / rel
        if p.is_symlink():
            raise CheckError(f"symlink forbidden inside AWS-LC directory: {p}")


def validate_awslc_dir(awslc_dir: Path, target: str) -> Path:
    st = os.lstat(awslc_dir) if awslc_dir.exists() or awslc_dir.is_symlink() else None
    if st is None or stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
        raise CheckError(f"AWS-LC directory does not exist or is a symlink: {awslc_dir}")
    resolved = awslc_dir.resolve()
    if str(resolved) in SYSTEM_FORBIDDEN_ROOTS:
        raise CheckError(f"refusing system directory as AWS-LC root: {resolved}")
    _reject_symlinks_under(awslc_dir)

    for rel in REQUIRED_HEADERS:
        hdr = awslc_dir / rel
        if not hdr.exists() or hdr.is_symlink() or not hdr.is_file():
            raise CheckError(f"missing required AWS-LC header: {hdr}")

    meta_path = awslc_dir / "metadata.json"
    if meta_path.exists() or meta_path.is_symlink():
        if meta_path.is_symlink() or not meta_path.is_file():
            raise CheckError(f"invalid metadata.json in AWS-LC root: {meta_path}")
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        if not isinstance(meta, dict):
            raise CheckError(f"invalid metadata.json payload in {awslc_dir}")
        meta_target = meta.get("target")
        if meta_target != target:
            raise CheckError(
                f"AWS-LC metadata target mismatch in {awslc_dir}: "
                f"expected '{target}', got '{meta_target}'"
            )
        prefix = (
            meta.get("upstream", {}).get("aws-lc", {}).get("symbol_prefix")
            if isinstance(meta.get("upstream"), dict)
            else None
        )
        if prefix != EXPECTED_PREFIX:
            raise CheckError(
                f"AWS-LC metadata symbol_prefix mismatch in {awslc_dir}: "
                f"expected '{EXPECTED_PREFIX}', got '{prefix}'"
            )
    return resolved


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _safe_tar_member(raw: str) -> str:
    if not raw or "\x00" in raw or "\\" in raw:
        raise CheckError(f"unsafe tar member path: {raw!r}")
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in raw):
        raise CheckError(f"control character in tar member path: {raw!r}")
    if raw.startswith("/"):
        raise CheckError(f"absolute tar member path: {raw!r}")
    if any(part == ".." for part in raw.split("/")):
        raise CheckError(f"parent traversal in tar member path: {raw!r}")
    norm = posixpath.normpath(raw)
    if norm.startswith("/") or norm == ".." or norm.startswith("../"):
        raise CheckError(f"escaping tar member path: {raw!r}")
    return norm


def extract_verified_targz(archive_path: Path, expected_sha256: str, dest: Path, target: str) -> Path:
    if archive_path.is_symlink() or not archive_path.is_file():
        raise CheckError(f"archive is not a regular file: {archive_path}")
    actual_sha256 = _sha256_file(archive_path)
    if actual_sha256 != expected_sha256:
        raise CheckError(
            f"SHA-256 mismatch for {archive_path.name}: "
            f"expected {expected_sha256}, got {actual_sha256}"
        )

    dest.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest, prefix=".stage-") as tmp:
        stage = Path(tmp)
        stage_real = stage.resolve()
        total = 0
        with tarfile.open(archive_path, "r:gz") as tf:
            members = tf.getmembers()
            for info in members:
                norm = _safe_tar_member(info.name)
                if info.isdir():
                    if norm != ".":
                        out_dir = (stage / norm).resolve()
                        if out_dir != stage_real and stage_real not in out_dir.parents:
                            raise CheckError(f"tar directory escapes stage root: {info.name!r}")
                        out_dir.mkdir(parents=True, exist_ok=True)
                elif info.isreg():
                    if info.size < 0:
                        raise CheckError(f"negative tar member size: {info.name!r}")
                    total += info.size
                    if total > MAX_EXTRACTED_BYTES:
                        raise CheckError("extracted AWS-LC archive exceeds safety size limit")
                    out_file = (stage / norm).resolve()
                    if stage_real not in out_file.parents:
                        raise CheckError(f"tar file escapes stage root: {info.name!r}")
                    out_file.parent.mkdir(parents=True, exist_ok=True)
                    src_fh = tf.extractfile(info)
                    if src_fh is None:
                        raise CheckError(f"could not read tar member: {info.name!r}")
                    with src_fh, out_file.open("wb") as dst_fh:
                        shutil.copyfileobj(src_fh, dst_fh)
                else:
                    raise CheckError(
                        f"non-regular entry forbidden in AWS-LC archive: {info.name!r}"
                    )

        payload: Path | None = None
        if (stage / "include").is_dir() or (stage / "lib").is_dir():
            payload = stage
        else:
            children = list(stage.iterdir())
            if len(children) == 1 and children[0].is_dir() and not children[0].is_symlink():
                only = children[0]
                if (only / "include").is_dir() or (only / "lib").is_dir():
                    payload = only
        if payload is None:
            raise CheckError(
                "AWS-LC archive must contain include/ or lib/ at root or under one top-level directory"
            )

        validate_awslc_dir(payload, target)
        (payload / VERIFIED_RECEIPT).write_text(f"{expected_sha256}\n", encoding="utf-8")

        slot = dest / expected_sha256
        if slot.is_symlink():
            slot.unlink()
        elif slot.exists():
            shutil.rmtree(slot)
        os.replace(payload, slot)
        return validate_awslc_dir(slot, target)


def _download_archive(url: str, dest: Path) -> None:
    cmd = [
        "curl",
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "30",
        "--max-time",
        "600",
        "--max-filesize",
        str(MAX_ARCHIVE_BYTES),
        "--retry",
        "3",
        "--retry-delay",
        "2",
        "-o",
        str(dest),
        "--",
        url,
    ]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        raise CheckError(f"failed to download AWS-LC archive '{url}': {res.stderr.strip()}")


def resolve_awslc_root(
    spec: ArchiveSpec,
    awslc_dir: Path | None,
    pkg_cache: Path | None,
    cache_dir: Path | None,
    archive_file: Path | None,
    fetch: bool,
) -> Path:
    if awslc_dir is not None:
        return validate_awslc_dir(awslc_dir, spec.target)

    if archive_file is not None:
        if spec.target == "windows-x64":
            raise CheckError("tar.gz extraction supports linux-x64 and linux-arm64 only")
        base = cache_dir if cache_dir is not None else Path(tempfile.mkdtemp(prefix="awslc-"))
        return extract_verified_targz(archive_file, spec.sha256, base, spec.target)

    if pkg_cache is not None:
        slot = pkg_cache / "native" / spec.sha256
        if slot.exists() or slot.is_symlink():
            return validate_awslc_dir(slot, spec.target)
        if not fetch:
            raise CheckError(
                f"pinned AWS-LC archive '{spec.sha256}' for '{spec.target}' is missing from {slot}"
            )

    if cache_dir is not None:
        slot = cache_dir / spec.sha256
        receipt = slot / VERIFIED_RECEIPT
        if (
            slot.is_dir()
            and not slot.is_symlink()
            and receipt.is_file()
            and not receipt.is_symlink()
            and receipt.read_text(encoding="utf-8").strip() == spec.sha256
        ):
            return validate_awslc_dir(slot, spec.target)

    if not fetch:
        raise CheckError(
            f"no unpacked AWS-LC directory available for '{spec.target}' ({spec.sha256}); "
            "pass --awslc-dir, --pkg-cache, or --fetch"
        )
    if spec.target == "windows-x64":
        raise CheckError("automatic --fetch extraction supports linux-x64 and linux-arm64 only")

    target_cache = cache_dir if cache_dir is not None else Path(tempfile.mkdtemp(prefix="awslc-"))
    target_cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target_cache, prefix=".dl-") as tmp_dl:
        dl_path = Path(tmp_dl) / "awslc.tar.gz"
        _download_archive(spec.url, dl_path)
        return extract_verified_targz(dl_path, spec.sha256, target_cache, spec.target)


def parse_depfile(dep_path: Path) -> list[str]:
    """Parse header paths from a clang -MD -MF Makefile dependency file."""
    if not dep_path.is_file():
        raise CheckError(f"missing compiler dependency file: {dep_path}")
    raw = dep_path.read_text(encoding="utf-8", errors="replace")
    raw = raw.replace("\\\r\n", " ").replace("\\\n", " ")
    if ":" not in raw:
        raise CheckError(f"malformed compiler dependency file: {dep_path}")
    _, rhs = raw.split(":", 1)
    deps: list[str] = []
    cur: list[str] = []
    i = 0
    n = len(rhs)
    while i < n:
        ch = rhs[i]
        if ch == "\\" and i + 1 < n and rhs[i + 1] in (" ", "\\", "#"):
            cur.append(rhs[i + 1])
            i += 2
            continue
        if ch.isspace():
            if cur:
                deps.append("".join(cur))
                cur = []
            i += 1
            continue
        cur.append(ch)
        i += 1
    if cur:
        deps.append("".join(cur))
    return deps


def verify_depfile_headers(
    deps: Sequence[str],
    awslc_include_real: Path,
    c_source: Path,
    expect_openssl: bool,
) -> int:
    """Ensure every resolved openssl/ header comes strictly from awslc_include_real."""
    awslc_ossl_prefix = (awslc_include_real / "openssl").as_posix().rstrip("/") + "/"
    c_source_real = c_source.resolve()
    awslc_ossl_hits = 0
    for dep in deps:
        dep_path = Path(dep)
        if not dep_path.is_absolute():
            dep_path = (c_source.parent / dep_path).resolve()
        else:
            dep_path = dep_path.resolve()
        if dep_path == c_source_real:
            continue
        norm = PurePosixPath(dep_path.as_posix()).as_posix()
        norm_lower = norm.lower()
        if "/openssl/" in norm_lower:
            if not norm.startswith(awslc_ossl_prefix):
                if _SYS_OPENSSL_PATH_RE.match(norm_lower):
                    raise CheckError(
                        f"{c_source}: resolved system OpenSSL header '{norm}' "
                        f"(expected under '{awslc_ossl_prefix}')"
                    )
                raise CheckError(
                    f"{c_source}: resolved unexpected OpenSSL header '{norm}' "
                    f"(expected under '{awslc_ossl_prefix}')"
                )
            awslc_ossl_hits += 1
    if expect_openssl and awslc_ossl_hits == 0:
        raise CheckError(
            f"{c_source}: includes openssl/ headers but resolved none under '{awslc_ossl_prefix}'"
        )
    return awslc_ossl_hits


def check_sources(
    repo_root: Path,
    target: str,
    cc: str,
    awslc_dir: Path | None = None,
    pkg_cache: Path | None = None,
    cache_dir: Path | None = None,
    archive_file: Path | None = None,
    fetch: bool = False,
    sources: Sequence[str] | None = None,
    cc_target: str | None = None,
    sysroot: str | None = None,
) -> tuple[ArchiveSpec, Path, int, int]:
    c_sources = discover_c_sources(repo_root, sources)
    spec, openssl_sources = select_pinned_archive(repo_root, c_sources, target)
    openssl_set = set(openssl_sources)
    awslc_root = resolve_awslc_root(
        spec=spec,
        awslc_dir=awslc_dir,
        pkg_cache=pkg_cache,
        cache_dir=cache_dir,
        archive_file=archive_file,
        fetch=fetch,
    )
    awslc_include_real = (awslc_root / "include").resolve()

    total_ossl_hits = 0
    with tempfile.TemporaryDirectory(prefix="c11-deps-") as tmp:
        tmp_dir = Path(tmp)
        for idx, src in enumerate(c_sources):
            dep_path = tmp_dir / f"src-{idx}.d"
            cmd = [
                cc,
                "-std=c11",
                "-D_POSIX_C_SOURCE=200809L",
                "-fsyntax-only",
                "-I",
                str(awslc_include_real),
                "-MD",
                "-MF",
                str(dep_path),
            ]
            if cc_target:
                cmd.append(f"--target={cc_target}")
            if sysroot:
                cmd.append(f"--sysroot={sysroot}")
            cmd.append(str(src))

            res = subprocess.run(cmd, capture_output=True, text=True)
            if dep_path.is_file():
                deps = parse_depfile(dep_path)
                total_ossl_hits += verify_depfile_headers(
                    deps=deps,
                    awslc_include_real=awslc_include_real,
                    c_source=src,
                    expect_openssl=False,
                )
            if res.returncode != 0:
                detail = (res.stderr or res.stdout).strip()
                raise CheckError(f"{src}: C11 syntax check failed (exit {res.returncode}):\n{detail}")
            if not dep_path.is_file():
                raise CheckError(f"{src}: compiler did not emit dependency file")
            if src in openssl_set:
                deps = parse_depfile(dep_path)
                verify_depfile_headers(
                    deps=deps,
                    awslc_include_real=awslc_include_real,
                    c_source=src,
                    expect_openssl=True,
                )

    return spec, awslc_root, len(c_sources), total_ossl_hits


def main(argv: Sequence[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description="Check C11 shims strictly against manifest-pinned AWS-LC headers."
    )
    ap.add_argument("--repo-root", type=Path, default=Path("."))
    ap.add_argument("--target", choices=ALLOWED_TARGETS, required=True)
    ap.add_argument("--cc", default="clang")
    ap.add_argument("--cc-target", default=None)
    ap.add_argument("--sysroot", default=None)
    ap.add_argument("--awslc-dir", type=Path, default=None)
    ap.add_argument("--pkg-cache", type=Path, default=None)
    ap.add_argument("--cache-dir", type=Path, default=None)
    ap.add_argument("--archive", type=Path, default=None)
    ap.add_argument("--fetch", action="store_true")
    ap.add_argument("--sources", nargs="*", default=None)
    args = ap.parse_args(argv)

    try:
        spec, awslc_root, count, hits = check_sources(
            repo_root=args.repo_root,
            target=args.target,
            cc=args.cc,
            awslc_dir=args.awslc_dir,
            pkg_cache=args.pkg_cache,
            cache_dir=args.cache_dir,
            archive_file=args.archive,
            fetch=args.fetch,
            sources=args.sources,
            cc_target=args.cc_target,
            sysroot=args.sysroot,
        )
    except CheckError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1

    print(
        f"ok: checked {count} C11 source(s) for {spec.target} "
        f"using pinned AWS-LC {spec.sha256} at {awslc_root} "
        f"({hits} openssl/ header resolution(s), zero system OpenSSL headers)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
